//! `trusty-architect-tasks` W3d3 verbs (#12471): every `task-pulse` verb
//! (item c) and the `task-steer`, `task-reconcile`, `goal-reconcile` and
//! `work-driver` command lines (item d). Usage errors are compared with
//! the text Python 3's argparse printed for the same arguments; the verbs
//! read synthetic inputs and write only under the trial store.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use trusty_architect::il::json::Json;
use trusty_architect::tasks::track::shadow::ShadowRoot;

fn fixture(name: &str) -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_w3d3")
        .join(name);
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// A checkout: the store and inbox of `pulse_views.json`, its ledgers in
/// two projects named by `local/il-schedule.json`, and `gh`/`git` stubs.
fn world(root: &Path) -> PathBuf {
    let co = root.join("checkout");
    w(&co.join("ARCHITECT.md"), "# test checkout\n");
    let f = fixture("pulse_views.json");
    for d in f.arr("items") {
        let mut body = d.get("data").expect("data").clone();
        body.set("version", Json::Int(d.i("version").expect("v")));
        w(
            &co.join(format!("local/owner-queue/items/{}.json", d.s("id"))),
            &body.dump(),
        );
    }
    let lines = |v: &[Json]| {
        v.iter()
            .map(|m| format!("{}\n", m.dump()))
            .collect::<String>()
    };
    w(
        &co.join("inbox/pm-messages.jsonl"),
        &(lines(f.arr("msgs")) + "not json\n[1]\n"),
    );
    let shadow = ShadowRoot::new(&co.join("local/cache"));
    w(&shadow.task_compliance(), &lines(f.arr("misses")));
    w(&shadow.pulse_rejects(), &lines(&f.arr("misses")[..1]));
    w(&shadow.pulse_orphans(), &lines(&f.arr("misses")[..1]));
    let mut sessions = Vec::new();
    for (i, pair) in f.arr("ledgers").iter().enumerate() {
        let pair = pair.as_arr().expect("pair");
        let proj = root.join(format!("proj{i}"));
        w(&proj.join(".trusty-mpm/datg/state.json"), &pair[1].dump());
        let code = pair[1].s("code").to_owned();
        sessions.push(format!(
            r#"{{"name": "{}", "project": "{}", "code": "{code}"}}"#,
            pair[0].py_str(),
            proj.display()
        ));
    }
    sessions.push(format!(
        r#"{{"name": "tm-dup", "project": "{}", "code": "zyx"}}"#,
        root.join("proj0").display()
    ));
    sessions.push(format!(
        r#"{{"name": "tm-none", "project": "{}", "code": "qqq"}}"#,
        root.join("nowhere").display()
    ));
    w(
        &co.join("local/il-schedule.json"),
        &format!(r#"{{"sessions": [{}]}}"#, sessions.join(", ")),
    );
    // gh and git stubs answer the generator's runner table; anything else fails.
    let mut case = String::new();
    for (k, v) in f.get("runner").expect("runner").entries() {
        let body = v.py_str().replace('\'', "'\\''");
        case.push_str(&format!(
            "  '{}') printf '%s' '{body}' ;;\n",
            k.replace('\'', "'\\''")
        ));
    }
    let stub = |name: &str| {
        let script = format!("#!/bin/sh\ncase \"{name} $*\" in\n{case}  *) exit 1 ;;\nesac\n");
        let p = root.join("bin").join(name);
        w(&p, &script);
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    };
    stub("gh");
    stub("git");
    co
}

fn tasks(root: &Path, cwd: &Path, args: &[&str]) -> Output {
    let path = format!(
        "{}:{}",
        root.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", path)
        .env("HOME", root.join("home"))
        .output()
        .expect("run the binary")
}

fn tree(dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for e in std::fs::read_dir(dir).expect("read_dir").flatten() {
        let p = e.path();
        if p.is_dir() {
            tree(&p, out);
        } else {
            out.insert(p.clone(), std::fs::read(&p).expect("read"));
        }
    }
}

/// Every file outside the trial store, to prove a verb wrote nothing else.
fn outside(root: &Path, co: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    tree(root, &mut all);
    let shadow = co.join("local/cache/shadow");
    all.into_iter()
        .filter(|(p, _)| !p.starts_with(&shadow))
        .collect()
}

const PULSE_USAGE: &str = "usage: task_pulse.py [-h] [--inbox INBOX] [--dash-root DASH_ROOT]
                     [--schedule SCHEDULE] [--ledgers {none,own,all}]
                     {run,signals,stale,wip,compliance,status} ...
";

#[test]
fn cli_pulse_usage_errors_match_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let main = |m: &str| format!("{PULSE_USAGE}task_pulse.py: error: {m}\n");
    let cases: Vec<(Vec<&str>, String)> = vec![
        (vec![], main("the following arguments are required: verb")),
        (vec!["bogus"], main("argument verb: invalid choice: 'bogus' (choose from 'run', 'signals', 'stale', 'wip', 'compliance', 'status')")),
        (vec!["--ledgers", "x", "wip"], main("argument --ledgers: invalid choice: 'x' (choose from 'none', 'own', 'all')")),
        (vec!["--json", "stale"], main("unrecognized arguments: --json")),
        (vec!["status", "foo"], main("unrecognized arguments: foo")),
        (vec!["wip", "--inbox", "/x"], main("unrecognized arguments: --inbox /x")),
        (
            vec!["stale", "--hours", "x"],
            "usage: task_pulse.py stale [-h] [--hours HOURS] [--json]\ntask_pulse.py stale: error: argument --hours: invalid float value: 'x'\n".into(),
        ),
        (
            vec!["stale", "--hours"],
            "usage: task_pulse.py stale [-h] [--hours HOURS] [--json]\ntask_pulse.py stale: error: argument --hours: expected one argument\n".into(),
        ),
        (
            vec!["compliance", "--days", "1.5"],
            "usage: task_pulse.py compliance [-h] [--days DAYS] [--json]\ntask_pulse.py compliance: error: argument --days: invalid int value: '1.5'\n".into(),
        ),
    ];
    for (args, want) in cases {
        let mut argv = vec!["task-pulse"];
        argv.extend(&args);
        let out = tasks(&root, &co, &argv);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(text(&out.stderr), want, "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn cli_pulse_verbs_match_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let f = fixture("pulse_views.json");
    let before = outside(&root, &co);
    // The clock-free verbs print Python's lines exactly.
    for v in f.arr("verbs") {
        let argv: Vec<String> = v.arr("argv")[6..].iter().map(Json::py_str).collect();
        if !matches!(argv[0].as_str(), "wip" | "status" | "signals") {
            continue;
        }
        let mut args = vec!["task-pulse"];
        args.extend(argv.iter().map(String::as_str));
        let out = tasks(&root, &co, &args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{argv:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stdout), v.s("stdout"), "{argv:?}");
    }
    let s = f.get("signals").expect("signals");
    let out = tasks(&root, &co, &["task-pulse", "signals"]);
    assert_eq!(
        text(&out.stdout),
        s.s("stdout"),
        "signals: {}",
        text(&out.stderr)
    );
    let log = std::fs::read_to_string(ShadowRoot::new(&co.join("local/cache")).dashboard_writes())
        .expect("log");
    let ids: Vec<String> = log
        .lines()
        .map(|l| Json::parse(l).expect("line").s("id").to_owned())
        .collect();
    assert_eq!(
        ids,
        ["T93", "T99"],
        "the stamps go to the trial dashboard log"
    );
    // A clock-bound verb runs; its lines are checked against Python in tasks_w3d3_pulse_views.rs.
    for args in [["task-pulse", "stale"], ["task-pulse", "compliance"]] {
        let out = tasks(&root, &co, &args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    assert_eq!(
        before,
        outside(&root, &co),
        "task-pulse writes only under shadow/"
    );
}
