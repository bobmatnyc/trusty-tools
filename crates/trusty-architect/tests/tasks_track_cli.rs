//! `trusty-architect-tasks`: the script entry points of #12292 (W3d1).
//!
//! The progress stdout is the `missing-state` case of
//! `tests/fixtures/tasks_track/progress_run.json`, printed by the frozen
//! `task_progress.py` `main` (#12294; `--no-sync`: no sync is started). The other tests hold
//! the guard of #12292 item 3: no verb writes outside the trial store.
//! `sqlite3` comes from the host; `gh` is a stub on `PATH`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_track")
        .join(name);
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("fixture json")
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// An Architect checkout with live stores, and a home with transcripts.
fn world(root: &Path) -> PathBuf {
    let co = root.join("checkout");
    w(&co.join("ARCHITECT.md"), "# test checkout\n");
    // #12294: the points-rule world (ledger, dashboard root, events).
    let f = fixture("progress_run.json");
    w(
        &co.join("local/il/.trusty-mpm/datg/state.json"),
        f["ledger"].as_str().expect("ledger"),
    );
    let dash = co.join("local/owner-queue");
    for (rel, text) in f["dash"].as_object().expect("dash") {
        w(&dash.join(rel), text.as_str().expect("text"));
    }
    let db = co.join("local/cache/tasks.db");
    std::fs::create_dir_all(co.join("local/cache")).expect("mkdir");
    for q in f["sql"].as_array().expect("sql") {
        let ok = Command::new("sqlite3")
            .arg(&db)
            .arg(q.as_str().expect("q"))
            .status()
            .expect("the host sqlite3 is required");
        assert!(ok.success());
    }
    w(
        &co.join("local/architect.json"),
        &format!(
            "{{\"projects_root\": \"{}\"}}",
            root.join("repos").display()
        ),
    );
    w(
        &co.join("local/rig.json"),
        "{\"watched_repos\": [\"acme/x\"]}",
    );
    let scan = fixture("w3d1b_scan.json");
    w(
        &root.join("home/.claude/projects/p1/s1.jsonl"),
        scan["data"].as_str().expect("data"),
    );
    w(
        &root.join("bin/gh"),
        "#!/bin/sh\necho 'gh: not logged in' >&2\nexit 1\n",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root.join("bin/gh"), std::fs::Permissions::from_mode(0o755))
            .expect("chmod");
    }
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
        .env("CLAUDE_CONFIG_DIR", root.join("home/.claude"))
        .env("TRANSCRIPT_BASE", root.join("home/.claude/projects"))
        .env("TRUSTY_MPM_ROOT", root.join("home/.trusty-mpm"))
        .output()
        .expect("run the binary")
}

/// Every file under `dir` but the trial store, with its bytes.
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
fn cli_writes_only_under_the_shadow_dir() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let shadow = co.join("local/cache/shadow");
    let mut before = BTreeMap::new();
    tree(&root, &shadow, &mut before);
    let transcript = root.join("home/.claude/projects/p1/s1.jsonl");
    let runs: [&[&str]; 6] = [
        &["task-progress", "--no-sync"],
        &["task-tokens", "scan"],
        &["task-tokens", "report", "--days", "30"],
        &["track-gh"],
        &["task-ingest", "--path", transcript.to_str().expect("utf8")],
        &["task-ingest", "--stats"],
    ];
    for args in runs {
        let out = tasks(&root, &co, args);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    let mut after = BTreeMap::new();
    tree(&root, &shadow, &mut after);
    assert_eq!(
        after.keys().collect::<Vec<_>>(),
        before.keys().collect::<Vec<_>>(),
        "no file appeared outside shadow/"
    );
    assert!(after == before, "no file outside shadow/ changed");
    for name in [
        "tasks.db",
        "task-progress.json",
        "task-tokens-state.json",
        "track-gh.json",
        "il/state.json",
    ] {
        assert!(
            shadow.join(name).exists(),
            "{name} written in the trial store"
        );
    }
}

#[test]
fn cli_task_progress_prints_the_script_lines() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let out = tasks(&root, &co, &["task-progress", "--no-sync"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let f = fixture("progress_run.json");
    let case = f["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "missing-state")
        .expect("missing-state");
    assert_eq!(
        text(&out.stdout),
        case["runs"][0]["stdout"].as_str().expect("stdout")
    );
    let st = tasks(&root, &co, &["track-gh", "--dry-run"]);
    assert_eq!(text(&st.stdout), "track_gh: repos=1 new_rows=0 errors=1\n");
    assert!(
        text(&st.stderr).contains("track_gh: acme/x: gh: not logged in"),
        "{}",
        text(&st.stderr)
    );
    let ing = tasks(&root, &co, &["task-ingest", "--stats"]);
    assert_eq!(
        text(&ing.stdout),
        "{\"msgs\": 0, \"files\": 0, \"tokens\": 0, \"pm_events\": {}, \"unverified\": {\"msgs\": 0, \"tokens\": 0}, \"missing\": {\"msgs\": 0, \"tokens\": 0}, \"mismatch\": {\"msgs\": 0, \"tokens\": 0}}\n"
    );
}

/// `task_ingest.py --stats` at freeze `2b2096bf06`, `PM_EVENTS` unset,
/// printed these lines on the same rows (#12294).
#[test]
fn cli_ingest_stats_count_pm_events_as_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let first = tasks(&root, &co, &["task-ingest", "--stats"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let db = co.join("local/cache/shadow/tasks.db");
    rows(
        &db,
        "INSERT INTO pm_events VALUES('m2','aq-T1c',NULL,40,'stale',1.0),('m1','aq-T1c','T5a',40,'applied',1.0),('m3','aq-T2d','T5b',50,'applied',2.0);",
    );
    let st = tasks(&root, &co, &["task-ingest", "--stats"]);
    assert_eq!(st.status.code(), Some(0), "{}", text(&st.stderr));
    assert_eq!(
        text(&st.stdout),
        "{\"msgs\": 0, \"files\": 0, \"tokens\": 0, \"pm_events\": {\"applied\": 2, \"stale\": 1}, \"unverified\": {\"msgs\": 0, \"tokens\": 0}, \"missing\": {\"msgs\": 0, \"tokens\": 0}, \"mismatch\": {\"msgs\": 0, \"tokens\": 0}}\n"
    );
}

#[test]
fn cli_refuses_a_live_db() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let live = co.join("local/cache/tasks.db");
    let before = std::fs::read(&live).expect("live db");
    for verb in ["track-gh", "task-ingest"] {
        let out = tasks(&root, &co, &[verb, "--db", live.to_str().expect("utf8")]);
        assert_eq!(out.status.code(), Some(2), "{verb}");
        assert!(
            text(&out.stderr).contains("refusing --db"),
            "{}",
            text(&out.stderr)
        );
    }
    assert_eq!(
        std::fs::read(&live).expect("live db"),
        before,
        "the live store is untouched"
    );
    let trial = co.join("local/cache/shadow/tasks.db");
    let ok = tasks(
        &root,
        &co,
        &[
            "task-ingest",
            "--stats",
            "--db",
            trial.to_str().expect("utf8"),
        ],
    );
    assert_eq!(
        ok.status.code(),
        Some(0),
        "the trial store is accepted: {}",
        text(&ok.stderr)
    );
}

#[test]
fn cli_usage_errors_exit_2() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    for args in [
        &["bogus"][..],
        &["task-progress", "--bogus"],
        &["task-progress", "--since", "2026-11-20T11:00:00"],
        &["task-progress", "--task"],
        &["task-tokens"],
        &["task-tokens", "report", "--top", "x"],
        &["track-gh", "--repo"],
        &["task-ingest", "--path"],
    ] {
        assert_eq!(tasks(&root, &co, args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn the_binary_refuses_outside_a_checkout() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let out = tasks(&root, &root, &["task-progress"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("no Architect checkout"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(
        std::fs::read_dir(&root).expect("dir").count(),
        0,
        "nothing written"
    );
}

/// Why: no live-writer switch before the poller flip (#12292 item 3): the
/// binary must not start `il_dashboard_sync` in the shadow phase (#12294).
/// What: a `python3` stub first on `PATH` (and as `ARCHITECT_PYTHON`) that
/// would record any start; `task-progress --task` and a full run that moves
/// tasks, both runs that would sync, exit 0 and the stub never runs within
/// three seconds.
/// Test: `the_binary_starts_no_dashboard_sync`.
#[test]
fn the_binary_starts_no_dashboard_sync() {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let marker = root.join("sync-started");
    w(
        &co.join("scripts/il_dashboard_sync.py"),
        "raise SystemExit(0)\n",
    );
    let stub = root.join("bin/python3");
    w(
        &stub,
        &format!("#!/bin/sh\necho \"$@\" >> '{}'\n", marker.display()),
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let path = format!(
        "{}:{}",
        root.join("bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    for args in [
        &["task-progress", "--task", "aq-T0b"][..],
        &["task-progress"][..],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"))
            .args(args)
            .current_dir(&co)
            .env_clear()
            .env("PATH", &path)
            .env("HOME", root.join("home"))
            .env("ARCHITECT_PYTHON", &stub)
            .output()
            .expect("run the binary");
        assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
        assert!(
            !text(&out.stdout).is_empty(),
            "{args:?}: a run that would sync"
        );
    }
    for _ in 0..30 {
        assert!(
            !marker.exists(),
            "a sync was started: {:?}",
            std::fs::read_to_string(&marker)
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// One assistant message stamped now, so it sits inside every window.
// #12292: the NUL and sweep regressions.
fn message(id: &str, model: &str) -> String {
    let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
    format!(
        "{{\"type\":\"assistant\",\"message\":{{\"id\":\"{id}\",\"role\":\"assistant\",\"model\":\"{model}\",\"content\":[],\"usage\":{{\"input_tokens\":1,\"output_tokens\":2}}}},\"timestamp\":\"{ts}\"}}\n"
    )
}

/// `sqlite3 -json` rows of `sql` on `db`.
fn rows(db: &Path, sql: &str) -> Vec<Value> {
    let out = Command::new("sqlite3")
        .arg("-json")
        .arg(db)
        .arg(sql)
        .output()
        .expect("the host sqlite3 is required");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let t = text(&out.stdout);
    if t.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str(&t).expect("sqlite3 json")
}

#[test]
fn cli_task_progress_recopies_the_live_ledger_every_run() {
    // #12292 (Architect ruling 01:52Z): every run copies the live ledger again.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let live = co.join("local/il/.trusty-mpm/datg/state.json");
    let trial = co.join("local/cache/shadow/il/state.json");
    let first = tasks(&root, &co, &["task-progress", "--dry-run"]);
    assert_eq!(first.status.code(), Some(0), "{}", text(&first.stderr));
    let mut st: Value = serde_json::from_slice(&std::fs::read(&live).expect("live")).expect("json");
    st["recopy_marker"] = Value::from("second run");
    let live_text = st.to_string();
    std::fs::write(&live, &live_text).expect("live");
    let second = tasks(&root, &co, &["task-progress", "--dry-run"]);
    assert_eq!(second.status.code(), Some(0), "{}", text(&second.stderr));
    assert_eq!(
        std::fs::read_to_string(&trial).expect("trial ledger"),
        live_text,
        "the second run copied the changed live ledger"
    );
    assert_eq!(
        std::fs::read_to_string(&live).expect("live"),
        live_text,
        "the live ledger is read only"
    );
    // A copy that fails leaves the previous trial ledger whole, no temp file.
    std::fs::remove_file(&live).expect("rm");
    std::fs::create_dir(&live).expect("an unreadable ledger");
    let third = tasks(&root, &co, &["task-progress", "--dry-run"]);
    assert!(
        text(&third.stderr).contains("OSError"),
        "{}",
        text(&third.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&trial).expect("trial ledger"),
        live_text,
        "no truncated copy persists"
    );
    let names: Vec<String> = std::fs::read_dir(trial.parent().expect("il"))
        .expect("il")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(names.is_empty(), "temp files left: {names:?}");
}

#[test]
fn cli_track_gh_fails_closed_on_an_unreadable_live_db() {
    // #12292: an unreadable live tasks.db wrote rows with no task, for good.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    w(
        &root.join("bin/gh"),
        "#!/bin/sh\nif [ \"$1\" = run ]; then\n  printf '[{\"databaseId\": 7, \"status\": \"completed\", \"conclusion\": \"success\", \"displayTitle\": \"ci\", \"headSha\": \"abc\", \"updatedAt\": \"%s\"}]' \"$(date -u +%Y-%m-%dT%H:%M:%SZ)\"\nelse\n  echo '[]'\nfi\n",
    );
    std::fs::write(
        co.join("local/cache/tasks.db"),
        "not a database, not at all",
    )
    .expect("w");
    let out = tasks(&root, &co, &["track-gh"]);
    assert_ne!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stderr).contains("tasks.db"),
        "{}",
        text(&out.stderr)
    );
    let trial = co.join("local/cache/shadow/tasks.db");
    assert!(
        !trial.exists() || rows(&trial, "SELECT * FROM events").is_empty(),
        "no row was written"
    );
}

#[test]
fn cli_ingest_stores_a_transcript_with_a_nul() {
    // #12292: a NUL in a transcript string cut the sqlite3 script short.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let path = root.join("home/.claude/projects/p1/nul.jsonl");
    // The scan slices the raw bytes, so a raw NUL byte reaches the store.
    w(&path, &message("n1", "claude\0x"));
    let out = tasks(
        &root,
        &co,
        &["task-ingest", "--path", path.to_str().expect("utf8")],
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(text(&out.stderr).is_empty(), "{}", text(&out.stderr));
    let db = co.join("local/cache/shadow/tasks.db");
    assert_eq!(
        rows(&db, "SELECT msg_id, model FROM msgs"),
        vec![serde_json::json!({"msg_id": "n1", "model": "claude\u{FFFD}x"})]
    );
    assert_eq!(
        rows(&db, "SELECT count(*) AS n FROM cursors")[0]["n"],
        Value::from(1),
        "the cursor moved past the file"
    );
}

#[test]
fn cli_sweep_reports_a_failing_file_and_ingests_the_rest() {
    // #12292: one failing file stopped the sweep; every later file starved.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let projects = root.join("sweep");
    let (a, b) = (projects.join("p1/a.jsonl"), projects.join("p1/b.jsonl"));
    w(&a, &message("a1", "claude-x"));
    w(&b, &message("b1", "claude-x"));
    let st = tasks(&root, &co, &["task-ingest", "--stats"]);
    assert_eq!(st.status.code(), Some(0), "{}", text(&st.stderr));
    let db = co.join("local/cache/shadow/tasks.db");
    rows(
        &db,
        "CREATE TRIGGER boom BEFORE INSERT ON msgs WHEN NEW.file_id = (SELECT id FROM files WHERE path LIKE '%/a.jsonl') BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    );
    let projects_arg = projects.to_str().expect("utf8");
    let out = tasks(
        &root,
        &co,
        &["task-ingest", "--sweep", "--projects", projects_arg],
    );
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!("task_ingest: {}: ", a.display())) && err.contains("boom"),
        "{err}"
    );
    let cursors: Vec<Value> = rows(&db, "SELECT path FROM cursors ORDER BY path")
        .into_iter()
        .map(|r| r["path"].clone())
        .collect();
    assert_eq!(
        cursors,
        vec![Value::from(b.to_str().expect("utf8"))],
        "b was ingested after a failed; a's cursor did not move"
    );
    assert_eq!(
        rows(&db, "SELECT msg_id FROM msgs"),
        vec![serde_json::json!({"msg_id": "b1"})]
    );
}

#[test]
fn cli_sweep_prints_progress_on_stderr_only() {
    // #12497: a sweep printed nothing until it ended, minutes later on a
    // cold store; it now prints the file count and progress on stderr.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let projects = root.join("sweep");
    let n = 60;
    for i in 0..n {
        let id = format!("m{i:02}");
        w(
            &projects.join(format!("p1/{id}.jsonl")),
            &message(&id, "claude-x"),
        );
    }
    let projects_arg = projects.to_str().expect("utf8");
    let out = tasks(
        &root,
        &co,
        &["task-ingest", "--sweep", "--projects", projects_arg],
    );
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(text(&out.stdout), "", "stdout is the script's: empty");
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("task_ingest: sweep start, 60 fresh files"),
        "{err}"
    );
    // #12658: a line is due every 50 files or every 5 s, whichever comes
    // first, so N varies with speed. 60 files > 50 guarantees one N < 60.
    let mid = |l: &&str| {
        l.strip_prefix("task_ingest: sweep ")
            .and_then(|r| r.split_once("/60 files, "))
            .and_then(|(n, _)| n.parse::<usize>().ok())
            .is_some_and(|n| 0 < n && n < 60)
    };
    assert!(lines.iter().any(mid), "{err}");
    let last = lines.last().copied().unwrap_or_default();
    assert!(
        last.starts_with("task_ingest: sweep 60/60 files, 60 rows, ") && last.ends_with('s'),
        "{err}"
    );
    assert_eq!(
        rows(
            &co.join("local/cache/shadow/tasks.db"),
            "SELECT msg_id FROM msgs"
        )
        .len(),
        n
    );
}

#[test]
fn cli_sweep_with_no_fresh_files_prints_nothing() {
    // #12497: an empty sweep writes no start line; the poller runs one every 60 s.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let projects = root.join("sweep");
    std::fs::create_dir_all(projects.join("p1")).expect("mkdir");
    let projects_arg = projects.to_str().expect("utf8");
    let out = tasks(
        &root,
        &co,
        &["task-ingest", "--sweep", "--projects", projects_arg],
    );
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "", "no progress for an empty sweep");
    assert_eq!(text(&out.stdout), "", "stdout is the script's: empty");
}

#[test]
fn cli_defaults_follow_the_config_dir() {
    // #12292: with no TRANSCRIPT_BASE, task-tokens reads the claude-config
    // projects dir under the resolved config dir (#11821), and an
    // unresolvable config dir is an error, not a home fallback.
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let co = world(&root);
    let cfg = root.join("cfg");
    let scan = fixture("w3d1b_scan.json");
    w(
        &cfg.join(".trusty-tools/trusty-mpm/claude-config/projects/p1/s1.jsonl"),
        scan["data"].as_str().expect("data"),
    );
    let run = |dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_trusty-architect-tasks"))
            .args(["task-tokens", "scan"])
            .current_dir(&co)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", root.join("home"))
            .env("TRUSTY_MPM_CONFIG_DIR", dir)
            .output()
            .expect("run the binary")
    };
    let out = run(&cfg);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with("files=1 "),
        "the transcript under the config dir was scanned: {}",
        text(&out.stdout)
    );
    let out = run(Path::new("relative/cfg"));
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).starts_with("task_tokens: "),
        "{}",
        text(&out.stderr)
    );
}
