//! `trusty-architect-tasks task-progress` against the frozen script's `main`
//! (#12294 C1b).
//!
//! `tests/fixtures/tasks_track/progress_cli.json` is recorded by
//! `gen_progress_cli.py` from `task_progress.py` at freeze 2b2096bf06 over the
//! world of `progress_run.json`. Every case runs through `cli::run` in process
//! with a recording [`Deps::sync`], so no sync is ever started. The live
//! ledger sits at `<checkout>/local/il`, `tasks.db` at
//! `<checkout>/local/cache/tasks.db`, the dashboard root at `DASHBOARD_ROOT`.
//! `sqlite3` comes from the host. The JSON decoder's detail in a malformed
//! `state.json` message is cut on both sides before stderr is compared, as
//! `metail_parity` does.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::tasks::track::cli::{Deps, run, shadow_of};

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_track")
        .join(name);
    serde_json::from_slice(&std::fs::read(p).expect("golden")).expect("golden json")
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

/// One case's checkout under `root` (returned) and its dashboard root.
fn world(root: &Path, g: &Value, case: &Value) -> (PathBuf, PathBuf) {
    let co = root.join("co");
    let ledger = case["ledger"].as_str().or(g["ledger"].as_str());
    w(
        &co.join("local/il/.trusty-mpm/datg/state.json"),
        ledger.expect("ledger"),
    );
    let dash = root.join("dash");
    for (rel, text) in g["dash"].as_object().expect("dash") {
        w(&dash.join(rel), text.as_str().expect("text"));
    }
    let mt = UNIX_EPOCH + Duration::from_secs(g["mt"].as_u64().expect("mt"));
    std::fs::File::open(dash.join("step_progress"))
        .and_then(|d| d.set_modified(mt))
        .expect("pin the step_progress mtime");
    let db = co.join("local/cache/tasks.db");
    if case["broken_db"] == json!(true) {
        w(
            &db,
            "not a database at all, padded past the header size......",
        );
    } else {
        std::fs::create_dir_all(db.parent().expect("db parent")).expect("mkdir db dir");
        for q in g["sql"].as_array().expect("sql") {
            let ok = Command::new("sqlite3")
                .arg(&db)
                .arg(q.as_str().expect("q"))
                .status()
                .expect("the host sqlite3 is required");
            assert!(ok.success());
        }
    }
    if let Some(text) = case["state_file"].as_str() {
        w(&shadow_of(&co).progress_state(), text);
    }
    (co, dash)
}

/// The text of a `state.json malformed (...)` message with the decoder's
/// detail cut, as `metail_parity` cuts it; a `bad shape` detail is kept.
fn decoder_cut(s: &str) -> String {
    const HEAD: &str = "state.json malformed (";
    const TAIL: &str = "); refusing to write";
    match (s.find(HEAD), s.find(TAIL)) {
        (Some(a), Some(b)) if b > a && !s[a + HEAD.len()..].starts_with("bad shape)") => {
            format!("{}<decoder>{}", &s[..a + HEAD.len()], &s[b..])
        }
        _ => s.to_owned(),
    }
}

/// Why: the verb must print, exit and start the dashboard sync as `main`
/// does, for every argument the script's parser takes and refuses (#12294 C1b).
/// What: replays every recorded run (stdout, stderr with the world dir as
/// `<W>` and the decoder detail cut, exit code, `start_sync` argument lists)
/// through `cli::run`.
/// Test: `progress_cli_goldens_replay_through_the_cli`.
#[test]
fn progress_cli_goldens_replay_through_the_cli() {
    let g = fixture("progress_cli.json");
    let world_g = fixture(g["world"].as_str().expect("world"));
    let clock = FakeClock::new(world_g["now"].as_f64().expect("now"));
    let cases = g["cases"].as_array().expect("cases");
    assert!(cases.len() >= 20, "every recorded case");
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let tmp = tempfile::tempdir().expect("tmp");
        let root = std::fs::canonicalize(tmp.path()).expect("realpath");
        let (co, dash) = world(&root, &world_g, case);
        let dash_s = dash.to_string_lossy().into_owned();
        let env = move |k: &str| (k == "DASHBOARD_ROOT").then(|| dash_s.clone());
        for (i, r) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let mut syncs: Vec<Vec<String>> = Vec::new();
            let mut record = |a: &[String]| syncs.push(a.to_vec());
            let mut stdin = std::io::empty();
            let mut deps = Deps {
                clock: &clock,
                env: &env,
                checkout: Some(co.as_path()),
                home: Some(root.join("home")),
                exe: None,
                stdin: &mut stdin,
                sync: &mut record,
            };
            let mut argv = vec!["task-progress".to_owned()];
            for a in r["argv"].as_array().expect("argv") {
                argv.push(a.as_str().expect("arg").to_owned());
            }
            let out = run(&argv, &mut deps);
            let at = format!("{name} run {i}");
            assert_eq!(out.stdout, r["stdout"].as_str().expect("stdout"), "{at}");
            let root_s = root.to_string_lossy();
            assert_eq!(
                decoder_cut(&out.stderr.replace(root_s.as_ref(), "<W>")),
                decoder_cut(r["stderr"].as_str().expect("stderr")),
                "{at}"
            );
            assert_eq!(i64::from(out.code), r["rc"].as_i64().expect("rc"), "{at}");
            let want: Vec<Vec<String>> = serde_json::from_value(r["syncs"].clone()).expect("syncs");
            assert_eq!(syncs, want, "{at}");
        }
    }
}

/// Why: #12294 stated deviation (Architect ruling): an unreadable `tasks.db`
/// fails the verb closed, and no sync starts for it, `--task` included,
/// where the script exits 0 and starts the `--only` sync.
/// What: a corrupt `tasks.db`; per argv (full, `--task`, `--dry-run`): exit
/// 1, no stdout, exactly one stderr line naming the cause, no recorded
/// sync, the live ledger bytes unchanged and no state file.
/// Test: `progress_cli_fails_closed_on_an_unreadable_db`.
#[test]
fn progress_cli_fails_closed_on_an_unreadable_db() {
    let world_g = fixture("progress_run.json");
    let clock = FakeClock::new(world_g["now"].as_f64().expect("now"));
    for argv in [vec![], vec!["--task", "aq-T0b"], vec!["--dry-run"]] {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = std::fs::canonicalize(tmp.path()).expect("realpath");
        let case = json!({"broken_db": true, "state_file": null, "ledger": null});
        let (co, dash) = world(&root, &world_g, &case);
        let live = co.join("local/il/.trusty-mpm/datg/state.json");
        let live_before = std::fs::read(&live).expect("live ledger");
        let dash_s = dash.to_string_lossy().into_owned();
        let env = move |k: &str| (k == "DASHBOARD_ROOT").then(|| dash_s.clone());
        let mut syncs: Vec<Vec<String>> = Vec::new();
        let mut record = |a: &[String]| syncs.push(a.to_vec());
        let mut stdin = std::io::empty();
        let mut deps = Deps {
            clock: &clock,
            env: &env,
            checkout: Some(co.as_path()),
            home: Some(root.join("home")),
            exe: None,
            stdin: &mut stdin,
            sync: &mut record,
        };
        let mut args = vec!["task-progress".to_owned()];
        args.extend(argv.iter().map(|a| (*a).to_owned()));
        let out = run(&args, &mut deps);
        let at = format!("{argv:?}");
        assert_eq!(out.code, 1, "{at}: {}", out.stderr);
        assert_eq!(out.stdout, "", "{at}: no partial stdout");
        assert_eq!(out.stderr.lines().count(), 1, "{at}: {}", out.stderr);
        assert!(
            out.stderr
                .starts_with("task_progress: tasks.db unreadable: ")
                && out.stderr.ends_with('\n'),
            "{at}: {}",
            out.stderr
        );
        assert!(syncs.is_empty(), "{at}: no sync: {syncs:?}");
        assert_eq!(
            std::fs::read(&live).expect("live ledger"),
            live_before,
            "{at}"
        );
        assert!(
            !shadow_of(&co).progress_state().exists(),
            "{at}: no state saved"
        );
    }
}

/// Holds an exclusive lock on `db` until dropped (a `sqlite3` child in a
/// `BEGIN EXCLUSIVE` transaction).
struct DbLock(std::process::Child);

impl DbLock {
    /// Returns once the child has printed its marker after `BEGIN EXCLUSIVE`;
    /// `.bail on` makes a failed `BEGIN` end the child, so no marker comes.
    fn hold(db: &Path) -> Self {
        use std::io::{BufRead, Write};
        let mut child = Command::new("sqlite3")
            .args(["-bail", "-cmd", ".timeout 10000"])
            .arg(db)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("the host sqlite3 is required");
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(b"BEGIN EXCLUSIVE;\nSELECT 'held';\n")
            .expect("begin");
        stdin.flush().expect("flush");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.as_mut().expect("stdout"))
            .read_line(&mut line)
            .expect("read the marker");
        if line.trim() != "held" {
            let _ = child.kill();
            panic!("the lock was never taken: {line:?}");
        }
        Self(child)
    }
}

impl Drop for DbLock {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Why: #12294 C1 owed gap: a `tasks.db` another process holds locked is
/// unreadable too, and must fail the verb closed like a corrupt one.
/// What: a valid db held under `BEGIN EXCLUSIVE` by a `sqlite3` child; a full
/// run exits 1 with one `tasks.db unreadable: ...locked...` line, no stdout,
/// no sync, the live ledger unchanged and no state file.
/// Test: `progress_cli_fails_closed_on_a_locked_db`.
#[test]
fn progress_cli_fails_closed_on_a_locked_db() {
    let world_g = fixture("progress_run.json");
    let clock = FakeClock::new(world_g["now"].as_f64().expect("now"));
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let case = json!({"broken_db": false, "state_file": null, "ledger": null});
    let (co, dash) = world(&root, &world_g, &case);
    let live = co.join("local/il/.trusty-mpm/datg/state.json");
    let live_before = std::fs::read(&live).expect("live ledger");
    let lock = DbLock::hold(&co.join("local/cache/tasks.db"));
    let dash_s = dash.to_string_lossy().into_owned();
    let env = move |k: &str| (k == "DASHBOARD_ROOT").then(|| dash_s.clone());
    let mut syncs: Vec<Vec<String>> = Vec::new();
    let mut record = |a: &[String]| syncs.push(a.to_vec());
    let mut stdin = std::io::empty();
    let mut deps = Deps {
        clock: &clock,
        env: &env,
        checkout: Some(co.as_path()),
        home: Some(root.join("home")),
        exe: None,
        stdin: &mut stdin,
        sync: &mut record,
    };
    let out = run(&["task-progress".to_owned()], &mut deps);
    drop(lock);
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert_eq!(out.stdout, "");
    assert_eq!(out.stderr.lines().count(), 1, "{}", out.stderr);
    assert!(
        out.stderr
            .starts_with("task_progress: tasks.db unreadable: ")
            && out.stderr.contains("locked"),
        "{}",
        out.stderr
    );
    assert!(syncs.is_empty(), "no sync: {syncs:?}");
    assert_eq!(std::fs::read(&live).expect("live ledger"), live_before);
    assert!(!shadow_of(&co).progress_state().exists(), "no state saved");
}
