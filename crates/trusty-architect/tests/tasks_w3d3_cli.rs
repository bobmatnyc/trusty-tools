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

// ---- item d: task-steer, task-reconcile, goal-reconcile, work-driver ------

fn w3d2(name: &str) -> Json {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_w3d2")
        .join(name);
    Json::parse(&std::fs::read_to_string(p).expect("fixture")).expect("fixture json")
}

fn stub(root: &Path, name: &str, script: &str) {
    let p = root.join("bin").join(name);
    w(&p, script);
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs_f64()
}

fn lines_of(p: &Path) -> Vec<Json> {
    std::fs::read_to_string(p)
        .unwrap_or_default()
        .lines()
        .map(|l| Json::parse(l).expect("json line"))
        .collect()
}

#[test]
fn cli_w3d3_usage_errors_match_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let rec = "usage: task_reconcile.py [-h] [--in EST_IN] [--out EST_OUT] [--db DB]
                         [--il IL] [--json] [--dry-run]
                         {show,rollup,unattributed,set-est,push} [task]
task_reconcile.py: error: ";
    let goal = "usage: goal_reconcile.py [-h] [--root ROOT] [--il IL]
                         [--improvements IMPROVEMENTS] [--apply]
                         [--note-file NOTE_FILE]
goal_reconcile.py: error: ";
    let cases: Vec<(Vec<&str>, String)> = vec![
        (vec!["task-reconcile"], format!("{rec}the following arguments are required: cmd\n")),
        (
            vec!["task-reconcile", "bogus"],
            format!("{rec}argument cmd: invalid choice: 'bogus' (choose from 'show', 'rollup', 'unattributed', 'set-est', 'push')\n"),
        ),
        (vec!["task-reconcile", "set-est"], format!("{rec}set-est needs <task> --in N --out N\n")),
        (vec!["task-reconcile", "set-est", "T1", "--in", "x"], format!("{rec}argument --in: invalid int value: 'x'\n")),
        (vec!["task-reconcile", "show", "--zz"], format!("{rec}unrecognized arguments: --zz\n")),
        (vec!["task-reconcile", "push", "extra", "extra2"], format!("{rec}unrecognized arguments: extra2\n")),
        (vec!["goal-reconcile", "--zz"], format!("{goal}unrecognized arguments: --zz\n")),
        (vec!["goal-reconcile", "--note-file"], format!("{goal}argument --note-file: expected one argument\n")),
        (
            vec!["goal-reconcile", "--apply"],
            format!("goal_reconcile: IL not read (state.json missing; run init)\n{goal}--apply needs --note-file\n"),
        ),
        (
            vec!["work-driver"],
            "usage: trusty-architect-tasks work-driver [-h] [--dry-run] --cycle CYCLE\nwork-driver: error: the following arguments are required: --cycle\n".into(),
        ),
    ];
    for (args, want) in cases {
        let out = tasks(&root, &co, &args);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{args:?}: {}",
            text(&out.stderr)
        );
        assert_eq!(text(&out.stderr), want, "{args:?}");
    }
}

#[test]
fn cli_w3d3_steer_matches_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let before = outside(&root, &co);
    // task_steer.py main: (argv, stdout); any argv but `add <ref> <text>` prints nothing.
    let runs: [(&[&str], &str); 5] = [
        (
            &["add", "zyx-T0b", "go   left\tnow", "--by", "tm-z"],
            "ok\n",
        ),
        (&["add", "T96", "steer it"], "ok\n"),
        (&["add", "zyx-T99", "nobody"], "skipped\n"),
        (&["add", "T93", "   "], "skipped\n"),
        (&["show", "T93", "x"], ""),
    ];
    for (args, want) in runs {
        let mut argv = vec!["task-steer"];
        argv.extend(args);
        let out = tasks(&root, &co, &argv);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert_eq!(text(&out.stdout), want, "{args:?}: {}", text(&out.stderr));
    }
    let out = tasks(&root, &co, &["task-steer", "add", "T93", "x", "--by"]);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a trailing --by raised IndexError"
    );
    let log = lines_of(&ShadowRoot::new(&co.join("local/cache")).dashboard_writes());
    let got: Vec<(String, i64, String, String)> = log
        .iter()
        .map(|l| {
            let e = l
                .get("data")
                .expect("data")
                .arr("steer_requests")
                .last()
                .cloned()
                .expect("entry");
            (
                l.s("id").to_owned(),
                l.i("if_version").expect("v"),
                e.s("text").to_owned(),
                e.s("by").to_owned(),
            )
        })
        .collect();
    let want = [
        (
            "T93".to_owned(),
            3,
            "go left now".to_owned(),
            "tm-z".to_owned(),
        ),
        (
            "T96".to_owned(),
            2,
            "steer it".to_owned(),
            "tm-architect".to_owned(),
        ),
    ];
    assert_eq!(got, want);
    assert_eq!(
        before,
        outside(&root, &co),
        "task-steer writes only under shadow/"
    );
}

/// A checkout with W3d2's reconcile fixture: `tasks.db` and the IL ledger.
fn reconcile_world(root: &Path) -> (PathBuf, Json) {
    let co = world(root);
    let f = w3d2("reconcile.json");
    let db = co.join("local/cache/tasks.db");
    std::fs::create_dir_all(db.parent().expect("dir")).expect("mkdir");
    let out = Command::new("sqlite3")
        .arg(&db)
        .arg(f.s("sql"))
        .output()
        .expect("the host sqlite3 is required");
    assert!(out.status.success(), "sqlite3: {}", text(&out.stderr));
    w(
        &co.join("local/il/.trusty-mpm/datg/state.json"),
        &f.get("state").expect("state").dump(),
    );
    (co, f)
}

/// Python's `%s` of one pushed body: `{'act_in': 1, 'act_out': 2, 'act_models': 'x'}`.
fn body_repr(b: &Json) -> String {
    format!(
        "{{'act_in': {}, 'act_out': {}, 'act_models': '{}'}}",
        b.i("act_in").expect("in"),
        b.i("act_out").expect("out"),
        b.s("act_models")
    )
}

#[test]
fn cli_w3d3_reconcile_matches_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let (co, f) = reconcile_world(&root);
    let live = std::fs::read(co.join("local/il/.trusty-mpm/datg/state.json")).expect("live");
    let run = |args: &[&str]| {
        let mut argv = vec!["task-reconcile"];
        argv.extend(args);
        let out = tasks(&root, &co, &argv);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
        text(&out.stdout)
    };
    assert_eq!(run(&["show", "zyx-T01"]), format!("{}\n", f.s("show_text")));
    assert_eq!(run(&["unattributed"]), format!("{}\n", f.s("unattributed")));
    assert_eq!(run(&["rollup"]), format!("{}\n", f.s("rollup_text")));
    assert_eq!(
        &Json::parse(&run(&["rollup", "--json"])).expect("json"),
        f.get("rollup").expect("rollup")
    );
    // Python pushed with zyx-T02 inside its 5-minute window; every line it printed appears here.
    let dry = run(&["push", "--dry-run"]);
    for p in f.arr("push") {
        let p = p.as_arr().expect("pair");
        let line = format!("would set {}: {}", p[0].py_str(), body_repr(&p[1]));
        assert!(dry.lines().any(|l| l == line), "{line:?} in {dry:?}");
    }
    assert_eq!(
        run(&["set-est", "zyx-T06", "--in", "5", "--out", "6"]),
        "set zyx-T06 est_in=5 est_out=6\n"
    );
    let shadow = ShadowRoot::new(&co.join("local/cache"));
    let trial = Json::parse(
        &std::fs::read_to_string(shadow.progress_il().join("state.json")).expect("trial"),
    )
    .expect("json");
    let t6 = trial
        .arr("tasks")
        .iter()
        .find(|t| t.s("id") == "zyx-T06")
        .expect("T06");
    assert_eq!(
        (t6.i("est_in"), t6.i("est_out")),
        (Some(5), Some(6)),
        "the estimate lands on the trial ledger"
    );
    assert_eq!(
        std::fs::read(co.join("local/il/.trusty-mpm/datg/state.json")).expect("live"),
        live,
        "the live ledger is read only"
    );
    let out = tasks(
        &root,
        &co,
        &[
            "task-reconcile",
            "show",
            "--db",
            &root.join("none.db").display().to_string(),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).starts_with("task_reconcile: no usage data in "),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn cli_w3d3_goal_reconcile_matches_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    stub(&root, "tmux", "#!/bin/sh\nprintf 'tm-z\\ntm-other\\n'\n");
    w(
        &co.join("local/owner-queue/goals/G01.json"),
        r#"{"lifecycle": "active", "rank": 1, "kind": "directed", "sessions": ["tm-z", "tm-gone"], "version": 1}"#,
    );
    w(
        &co.join("local/owner-queue/goals/G02.json"),
        r#"{"lifecycle": "done", "rank": 2, "version": 1}"#,
    );
    w(
        &co.join("local/owner-queue/items/T50.json"),
        r#"{"kind": "task", "status": "open", "goal": "G01", "session": "tm-z", "version": 1}"#,
    );
    let before = outside(&root, &co);
    let out = tasks(&root, &co, &["goal-reconcile"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stderr),
        "goal_reconcile: IL not read (state.json missing; run init)\n"
    );
    let lines: Vec<Json> = text(&out.stdout)
        .lines()
        .map(|l| Json::parse(l).expect("line"))
        .collect();
    assert_eq!(
        lines.len(),
        2,
        "one active goal, then the improvements line"
    );
    let g = &lines[0];
    assert_eq!((g.s("goal"), g.i("open")), ("G01", Some(1)));
    assert_eq!(
        g.get("live_sessions"),
        Some(&Json::Arr(vec!["tm-z".into()]))
    );
    let flags: Vec<String> = g.arr("flags").iter().map(Json::py_str).collect();
    assert!(
        flags.contains(&"finish_line_missing".to_owned())
            && flags.contains(&"session_not_live".to_owned()),
        "{flags:?}"
    );
    assert!(lines[1].get("improvements").is_some());
    w(&root.join("notes.json"), r#"{"G01": "on track"}"#);
    let note = root.join("notes.json").display().to_string();
    let out = tasks(
        &root,
        &co,
        &["goal-reconcile", "--apply", "--note-file", &note],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("reconciled G01\n"),
        "{}",
        text(&out.stdout)
    );
    let log = lines_of(&ShadowRoot::new(&co.join("local/cache")).dashboard_writes());
    assert_eq!((log[0].s("coll"), log[0].s("id")), ("goals", "G01"));
    assert_eq!(
        log[0].get("data").expect("data").s("reconcile_note"),
        "on track"
    );
    w(&root.join("bad.json"), r#"{"G09": "x"}"#);
    let bad = root.join("bad.json").display().to_string();
    let out = tasks(
        &root,
        &co,
        &["goal-reconcile", "--apply", "--note-file", &bad],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).ends_with("goal_reconcile: G09 is not an active goal\n"),
        "{}",
        text(&out.stderr)
    );
    let mut after = outside(&root, &co);
    after.retain(|p, _| !p.ends_with("notes.json") && !p.ends_with("bad.json"));
    assert_eq!(before, after, "goal-reconcile writes only under shadow/");
}

#[test]
fn cli_w3d3_work_driver_writes_only_the_shadow() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    w(
        &co.join("local/rig.json"),
        r#"{"work_driver_skip": ["tm-skip-*"], "owner_handles": ["Lead"]}"#,
    );
    let il = root.join("il-a.json");
    w(
        &il,
        r#"{"tasks": [{"id": "zyx-T01", "status": "open"}, {"id": "zyx-T02", "status": "open"}],
            "session": {"waiting_on": [{"who": "lead", "what": "zyx-T02"}]}}"#,
    );
    let since = now() - 3600.0;
    let cycle = root.join("cycle.json");
    w(
        &cycle,
        &format!(
            r#"{{"panes": [["tm-a", {since}], ["tm-skip-1", {since}], ["tm-architect", {since}], ["tm-b", null]],
                "band": "open", "projection": 50.0, "multi": null, "quiet": [], "il": {{"tm-a": "{}"}}}}"#,
            il.display()
        ),
    );
    let cyc = cycle.display().to_string();
    let before = outside(&root, &co);
    let out = tasks(&root, &co, &["work-driver", "--dry-run", "--cycle", &cyc]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let printed = text(&out.stdout);
    let reasons: Vec<String> = printed
        .lines()
        .map(|l| {
            Json::parse(l.trim_start_matches("  work-driver "))
                .expect("line")
                .s("reason")
                .to_owned()
        })
        .collect();
    assert_eq!(
        reasons,
        [
            "would_send (1 unblocked of 2 tasks, 0 owed)",
            "skip_list",
            "skip_list"
        ],
        "{printed}"
    );
    let shadow = ShadowRoot::new(&co.join("local/cache"));
    assert!(
        !shadow.work_driver_state().exists(),
        "a dry run writes nothing"
    );
    let out = tasks(&root, &co, &["work-driver", "--cycle", &cyc]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let log = lines_of(&shadow.work_driver_log());
    let sent: Vec<&Json> = log.iter().filter(|l| l.s("session") == "tm-a").collect();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].s("outcome"),
        "failed",
        "no sender before q8: the cue is logged as not sent"
    );
    let st = Json::parse(&std::fs::read_to_string(shadow.work_driver_state()).expect("state"))
        .expect("json");
    assert_eq!(
        st.get("tm-a").expect("tm-a").arr("sent").len(),
        1,
        "the trial cap counts it"
    );
    assert_eq!(
        before,
        outside(&root, &co),
        "work-driver writes only under shadow/"
    );
}

// ---- review round (#12471): fail-closed ledger shape, tmux errors -------

/// `trusty-architect-tasks` with `PATH` set to exactly `path`.
fn tasks_with_path(root: &Path, cwd: &Path, path: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", path)
        .env("HOME", root.join("home"))
        .output()
        .expect("run the binary")
}

#[test]
fn cli_pulse_run_holds_the_cursor_on_a_bad_ledger() {
    // #12471: a ledger state.json that does not parse, or parses to the
    // wrong shape, stops `run` with exit 1 before the line that needs it.
    for bad in ["{corrupt", "{}", "[]", "null", r#"{"tasks": 5}"#] {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = std::fs::canonicalize(tmp.path()).expect("realpath");
        let co = world(&root);
        // The first PM line tags zyx-T0b; proj0 holds the zyx ledger.
        w(&root.join("proj0/.trusty-mpm/datg/state.json"), bad);
        let out = tasks(&root, &co, &["task-pulse", "run"]);
        assert_eq!(out.status.code(), Some(1), "{bad}: {}", text(&out.stdout));
        let first = text(&out.stdout);
        assert!(
            first.starts_with("zyx-T0b: error (ledger unreadable: "),
            "{bad}: {first}"
        );
        let shadow = ShadowRoot::new(&co.join("local/cache"));
        let st = Json::parse(&std::fs::read_to_string(shadow.pulse_state()).expect("state"))
            .expect("json");
        assert_eq!(
            st.i("offset"),
            Some(0),
            "{bad}: the cursor holds before the line"
        );
        assert!(
            !shadow.pulse_orphans().exists()
                || !std::fs::read_to_string(shadow.pulse_orphans())
                    .expect("o")
                    .contains("zyx-T0b"),
            "{bad}: not an orphan"
        );
    }
}

#[test]
fn cli_w3d3_goal_reconcile_fails_when_tmux_cannot_start() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    w(
        &co.join("local/owner-queue/goals/G01.json"),
        r#"{"lifecycle": "active", "rank": 1, "sessions": ["tm-z"], "version": 1}"#,
    );
    w(&root.join("notes.json"), r#"{"G01": "on track"}"#);
    let note = root.join("notes.json").display().to_string();
    // No tmux on PATH: no live-session answer, so no goal is judged and nothing is stamped.
    let bin = root.join("bin").display().to_string();
    let out = tasks_with_path(
        &root,
        &co,
        &bin,
        &["goal-reconcile", "--apply", "--note-file", &note],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("goal_reconcile: tmux: "),
        "{}",
        text(&out.stderr)
    );
    assert!(text(&out.stdout).is_empty());
    assert!(
        !ShadowRoot::new(&co.join("local/cache"))
            .dashboard_writes()
            .exists(),
        "no note stamped"
    );
    // `tmux ls` with no server exits non-zero: no live sessions, not an error.
    stub(
        &root,
        "tmux",
        "#!/bin/sh\necho 'no server running' >&2\nexit 1\n",
    );
    let out = tasks_with_path(&root, &co, &bin, &["goal-reconcile"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let g = Json::parse(text(&out.stdout).lines().next().expect("line")).expect("json");
    assert!(
        g.arr("flags")
            .iter()
            .any(|f| f.as_str() == Some("session_not_live"))
    );
}
