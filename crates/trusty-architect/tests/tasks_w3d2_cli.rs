//! `trusty-architect-tasks` W3d2 verbs (#12293): `factory-tasks`,
//! `task-tag`, `task-pulse`. Every verb reads the live store, inbox and
//! ledgers and writes only under the trial store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use trusty_architect::il::json::Json;

fn fixture(name: &str) -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_w3d2")
        .join(name);
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// A checkout with the factory fixture's store and inbox, and one ledger.
fn world(root: &Path) -> PathBuf {
    let co = root.join("checkout");
    w(&co.join("ARCHITECT.md"), "# test checkout\n");
    w(
        &co.join("local/architect.json"),
        "{\"owner_name\": \"Owner\"}",
    );
    w(
        &co.join("local/rig.json"),
        "{\"factory_sessions\": [\"tm-extra\", \"tm-a\"]}",
    );
    let f = fixture("factory.json");
    for (coll, docs) in f.get("docs").expect("docs").entries() {
        for d in docs.as_arr().expect("docs") {
            let mut body = d.get("data").expect("data").clone();
            body.set("version", Json::Int(d.i("version").expect("v")));
            w(
                &co.join(format!("local/owner-queue/{coll}/{}.json", d.s("id"))),
                &body.dump(),
            );
        }
    }
    let pulse = fixture("pulse.json");
    let pm = format!(
        "{}\n{}\n",
        f.s("pm").trim_end(),
        pulse.arr("lines1")[0].as_str().expect("l")
    );
    w(&co.join("inbox/pm-messages.jsonl"), &pm);
    let proj = root.join("proj");
    // #12471: `task-pulse run` loads a ledger with `datg.load_state`'s shape
    // check, so the fixture's tasks-only ledger gets the rest of a real state.
    let mut ledger =
        Json::parse(r#"{"code": "zyx", "v": 1, "next": {}, "goals": [], "items": []}"#)
            .expect("shape");
    let tasks = pulse
        .get("ledgers")
        .expect("l")
        .get("zyx")
        .expect("zyx")
        .get("tasks")
        .expect("tasks");
    ledger.set("tasks", tasks.clone());
    w(&proj.join(".trusty-mpm/datg/state.json"), &ledger.dump());
    w(
        &co.join("local/il-schedule.json"),
        &format!(
            "{{\"sessions\": [{{\"name\": \"tm-z\", \"project\": \"{}\", \"code\": \"zyx\"}}]}}",
            proj.display()
        ),
    );
    co
}

fn tasks(root: &Path, cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", root.join("home"))
        .output()
        .expect("run the binary")
}

fn tree(dir: &Path, skip: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for e in std::fs::read_dir(dir).expect("read_dir").flatten() {
        let p = e.path();
        if p.starts_with(skip) {
            continue;
        }
        if p.is_dir() {
            tree(&p, skip, out);
        } else {
            out.insert(p.clone(), std::fs::read(&p).expect("read"));
        }
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[test]
fn cli_w3d2_verbs_write_only_under_the_shadow_dir() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let shadow = co.join("local/cache/shadow");
    let mut before = BTreeMap::new();
    tree(&root, &shadow, &mut before);
    let runs: [(&[&str], i32); 8] = [
        (&["factory-tasks", "check"], 0),
        (&["factory-tasks", "seed", "--dry-run"], 0),
        (&["factory-tasks", "seed"], 0),
        (&["task-tag", "has-tag", "Task: T93"], 0),
        // #13308: no tm config, so the refuse default refuses; the miss is still logged.
        (
            &["task-tag", "relay-check", "--kind", "task-assign", "go"],
            3,
        ),
        (&["task-pulse", "run", "--dry-run"], 0),
        (&["task-pulse", "run"], 0),
        (&["task-pulse", "status"], 0),
    ];
    let mut outs = Vec::new();
    for (args, code) in runs {
        let out = tasks(&root, &co, args);
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}: {}",
            text(&out.stderr)
        );
        outs.push(text(&out.stdout));
    }
    let mut after = BTreeMap::new();
    tree(&root, &shadow, &mut after);
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>(),
        "no file appeared outside shadow/"
    );
    assert!(after == before, "no file outside shadow/ changed");
    // The overdue rows the script printed for this store (the check runs at
    // wall time, so every due time in the fixture is past).
    assert!(outs[0].contains("overdue T01 tm-a due "), "{}", outs[0]);
    assert!(outs[1].starts_with("would create T"), "{}", outs[1]);
    assert!(outs[2].starts_with("created T"), "{}", outs[2]);
    assert!(outs[6].ends_with("tag(s)\n"), "{}", outs[6]);
    assert!(outs[6].contains("zyx-T0b"), "{}", outs[6]);
    assert_eq!(
        outs[7],
        "task pulse: 0 rejects, 0 orphans, 1 compliance misses\n"
    );
    for name in [
        "dashboard-writes.jsonl",
        "pulse-state.json",
        "task-compliance.jsonl",
        "pulse-il-ops.jsonl",
    ] {
        assert!(shadow.join(name).exists(), "{name} in the trial store");
    }
}

#[test]
fn cli_w3d2_usage_errors_exit_2() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    for args in [
        &["factory-tasks"][..],
        &["factory-tasks", "bogus"],
        &["task-tag", "bogus"],
        &["task-pulse"],
        &["task-pulse", "run", "--ledgers", "some"],
    ] {
        let out = tasks(&root, &co, args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    let relay = ["task-tag", "relay-check", "--kind", "task-assign", "go"];
    // #13308: with no config the default refuses; only an explicit warn sends.
    let refused = tasks(&root, &co, &relay);
    assert_eq!(refused.status.code(), Some(3), "the default refuses");
    let config = root.join("home/.trusty-mpm/config.toml");
    w(&config, "[pm]\ntask_ref_mode = \"warn\"\n");
    let sent = tasks(&root, &co, &relay);
    assert_eq!(sent.status.code(), Some(0), "warn mode sends");
    // #12897: refuse comes from `[pm] task_ref_mode` in tm's config.toml.
    w(&config, "[pm]\ntask_ref_mode = \"refuse\"\n");
    let refused = tasks(
        &root,
        &co,
        &["task-tag", "relay-check", "--kind", "task-assign", "go"],
    );
    assert_eq!(refused.status.code(), Some(3), "refuse mode exits 3");
}

#[test]
fn cli_w3d2_task_pulse_fails_closed_on_a_corrupt_schedule() {
    // #12293: a corrupt il-schedule.json is not "no ledger": reading it so
    // made every IL tag an orphan and moved the cursor past it.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    w(&co.join("local/il-schedule.json"), "{not json");
    let shadow = co.join("local/cache/shadow");
    let out = tasks(&root, &co, &["task-pulse", "run"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("il-schedule.json"),
        "{}",
        text(&out.stderr)
    );
    for name in ["pulse-state.json", "task-pulse-orphans.jsonl"] {
        assert!(!shadow.join(name).exists(), "{name}: no cursor or orphan");
    }
}

/// A stdin that always fails, to prove `--stdin` reads the injected one.
struct BrokenStdin;

impl std::io::Read for BrokenStdin {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("injected stdin"))
    }
}

#[test]
fn cli_w3d2_task_pulse_stdin_reads_the_injected_reader() {
    // #12293: `--stdin` reads `Deps::stdin`, not the process's stdin.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let clock = trusty_architect::FakeClock::new(1_795_176_000.0);
    let env = |_: &str| -> Option<String> { None };
    let mut stdin = BrokenStdin;
    let mut sync = |_: &[String]| {};
    let mut deps = trusty_architect::tasks::track::cli::Deps {
        clock: &clock,
        env: &env,
        checkout: Some(co.as_path()),
        home: Some(root.join("home")),
        exe: None,
        stdin: &mut stdin,
        sync: &mut sync,
    };
    let argv: Vec<String> = ["task-pulse", "run", "--stdin", "--dry-run"]
        .map(str::to_owned)
        .to_vec();
    let out = trusty_architect::tasks::track::cli::run(&argv, &mut deps);
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert!(out.stderr.contains("injected stdin"), "{}", out.stderr);
}

/// A checkout with an empty store and two rig factory sessions.
fn bare_factory(root: &Path) -> PathBuf {
    let co = root.join("checkout");
    w(&co.join("ARCHITECT.md"), "# test checkout\n");
    w(
        &co.join("local/architect.json"),
        "{\"owner_name\": \"Sample\"}",
    );
    w(
        &co.join("local/rig.json"),
        "{\"factory_sessions\": [\"pm-one\", \"pm-two\"]}",
    );
    std::fs::create_dir_all(co.join("local/owner-queue/items")).expect("mkdir");
    co
}

#[test]
fn cli_factory_seed_dry_run_names_one_next_id() {
    // #12471: the script re-reads the store per session and a dry run writes
    // nothing, so every session it would create gets the same next id.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = bare_factory(&root);
    let out = tasks(&root, &co, &["factory-tasks", "seed", "--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let lines: Vec<Vec<String>> = text(&out.stdout)
        .lines()
        .map(|l| l.split(' ').map(str::to_owned).collect())
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0][..2], ["would", "create"]);
    assert_eq!(
        (&lines[0][3], &lines[1][3]),
        (&"pm-one".into(), &"pm-two".into())
    );
    assert_eq!(lines[0][2], lines[1][2], "one next id: {lines:?}");
    let real = tasks(&root, &co, &["factory-tasks", "seed"]);
    let ids: Vec<String> = text(&real.stdout)
        .lines()
        .map(|l| l.split(' ').nth(1).expect("id").to_owned())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1], "a real seed numbers them in turn");
}

#[test]
fn cli_dry_runs_create_no_dashboard_log() {
    // #12471: a dry run with nothing to write leaves no empty trial log.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = bare_factory(&root);
    let log = co.join("local/cache/shadow/dashboard-writes.jsonl");
    for (args, stdout) in [
        (&["factory-tasks", "seed", "--dry-run"][..], None),
        (&["factory-tasks", "check"], Some("")),
        (
            &["task-pulse", "signals", "--dry-run"],
            Some("no tasks with refs\n"),
        ),
    ] {
        let out = tasks(&root, &co, args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        if let Some(want) = stdout {
            assert_eq!(text(&out.stdout), want, "{args:?}");
        }
        assert!(!log.exists(), "{args:?} created {}", log.display());
    }
}

#[test]
fn cli_factory_usage_wraps_like_argparse() {
    // #12471: argparse wraps the usage at 78 columns.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = bare_factory(&root);
    let usage = "usage: factory_tasks.py [-h] [--root ROOT] [--dry-run] [--cadence CADENCE]\n                        {seed,check}\n";
    for (args, msg) in [
        (
            &["factory-tasks"][..],
            "the following arguments are required: cmd",
        ),
        (
            &["factory-tasks", "seed", "--cadence"],
            "argument --cadence: expected one argument",
        ),
    ] {
        let out = tasks(&root, &co, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(
            text(&out.stderr),
            format!("{usage}factory_tasks.py: error: {msg}\n"),
            "{args:?}"
        );
    }
}

#[test]
fn cli_task_tag_mode_is_the_tm_config_key() {
    // #12897: the mode is `[pm] task_ref_mode` only. A `local/task-mode` file is
    // named and ignored; no text exempts a relay; `--owner` does.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = bare_factory(&root);
    w(&co.join("local/task-mode"), "refuse\n");
    // #13308: the config says warn, so a removed file that were read would refuse.
    let config = root.join("home/.trusty-mpm/config.toml");
    w(&config, "[pm]\ntask_ref_mode = \"warn\"\n");
    let relay = |flag: &str, t: &str| {
        let mut args = vec!["task-tag", "relay-check", "--kind", "task-assign"];
        if !flag.is_empty() {
            args.push(flag);
        }
        args.push(t);
        tasks(&root, &co, &args)
    };
    let old = relay("", "go");
    assert_eq!(old.status.code(), Some(0), "the removed file is ignored");
    let err = text(&old.stderr);
    assert!(
        err.starts_with("task_tag: local/task-mode is removed and ignored; "),
        "{err}"
    );
    w(&config, "[pm]\ntask_ref_mode = \"refuse\"\n");
    for refused in ["[Sample via Codex 12:00] go", "URGENT go", "Task: T93 go"] {
        let out = relay("", refused);
        assert_eq!(
            out.status.code(),
            Some(3),
            "{refused}: {}",
            text(&out.stderr)
        );
    }
    let owner = relay("--owner", "go");
    assert_eq!(owner.status.code(), Some(0), "{}", text(&owner.stderr));
    let tagged = relay("", "go. Task: zz-T00@0101");
    assert_eq!(tagged.status.code(), Some(0), "{}", text(&tagged.stderr));
}
