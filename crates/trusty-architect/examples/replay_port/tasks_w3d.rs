//! The `replay_port` mirrors of the W3d2 and W3d3 task-script drivers (#12471 item e).
//!
//! Why: the #12293 AC1 replay clause replays recordings of `task_pulse.py`,
//! `task_tag.py`, `task_steer.py`, `task_reconcile.py`, `factory_tasks.py`,
//! `work_driver.py` and `goal_reconcile.py` against the port. Each recording
//! ran the script through `tests/fixtures/replay/<script>/driver.py`, which
//! points the script's checkout at the sandbox root and its writes at the
//! trial store, as the port does.
//! What: [`run`] runs `trusty-architect-tasks <verb>` (the library's
//! `tasks::track::cli::run`) with the working directory as the checkout, the
//! process environment and a `FakeClock` at the recorded instant. Two driver
//! steps are mirrored here: `task_reconcile` builds `local/cache/tasks.db`
//! from `local/cache/tasks.sql` with the host `sqlite3` and removes it after
//! the run, and `work_driver` sets each IL file named by `--cycle` to the
//! fixed mtime the driver sets.
//! #12299 adds `dashboard_feed` and `board_feed` (W4b slice 5), whose drivers
//! point the defaults at the trial store as the verbs do.
//! Test: `task_tag_recordings_replay_clean_against_the_port` and the other
//! tests in `tests/replay_tasks_w3d.rs`; `dashboard_feed_recordings_replay_clean_against_the_port`
//! and `board_feed_recordings_replay_clean_against_the_port` (tests/replay_feeds.rs).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use trusty_architect::tasks::track::cli::{Deps, run as tasks_run};
use trusty_architect::writers::Outcome;

use super::drivers::out;
use trusty_architect::{Clock, FakeClock, SystemClock};

/// The script each `replay_port` name stands for, and its verb.
const VERBS: [(&str, &str); 9] = [
    ("task_pulse", "task-pulse"),
    ("task_tag", "task-tag"),
    ("task_steer", "task-steer"),
    ("task_reconcile", "task-reconcile"),
    ("factory_tasks", "factory-tasks"),
    ("work_driver", "work-driver"),
    ("goal_reconcile", "goal-reconcile"),
    // #12299: W4b slice 5, the dashboard feeds (the same binary).
    ("dashboard_feed", "dashboard-feed"),
    ("board_feed", "board-feed"),
];

/// The IL mtime `work_driver/driver.py` sets (`IL_MTIME`).
const IL_MTIME: u64 = 1_795_780_800;

/// The `trusty-architect-tasks` verb for replay name `script`, if it is one.
pub fn verb(script: &str) -> Option<&'static str> {
    VERBS.iter().find(|(s, _)| *s == script).map(|(_, v)| *v)
}

/// Why: one replay of a W3d recording (see the module doc).
/// What: the verb on the working directory and the frozen clock, with the
/// two driver steps around it; `None` when `script` is not a W3d name.
pub fn run(script: &str, rest: &[String], frozen: Option<i64>) -> Option<Outcome> {
    let verb = verb(script)?;
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let at = frozen.map_or_else(|| SystemClock.now_unix(), |t| t as f64);
    let clock = FakeClock::new(at);
    let db = cwd.join("local/cache/tasks.db");
    let sql = cwd.join("local/cache/tasks.sql");
    let built = script == "task_reconcile" && sql.exists();
    if built && let Err(e) = build_db(&db, &sql) {
        return Some(out(String::new(), format!("replay_port: {e}\n"), 2));
    }
    if script == "work_driver" {
        pin_il_mtimes(rest);
    }
    let mut argv = vec![verb.to_owned()];
    argv.extend(rest.iter().cloned());
    let env = |k: &str| std::env::var(k).ok();
    let mut stdin = std::io::stdin();
    // #12294: a no-op, as in the binary — a replay starts no dashboard sync.
    let mut sync = |_: &[String]| {};
    let mut deps = Deps {
        clock: &clock,
        env: &env,
        checkout: Some(&cwd),
        home: std::env::var_os("HOME").map(Into::into),
        exe: None,
        stdin: &mut stdin,
        sync: &mut sync,
    };
    let out = tasks_run(&argv, &mut deps);
    if built {
        for p in [db.clone(), cwd.join("local/cache/tasks.db-journal")] {
            let _ = std::fs::remove_file(p);
        }
    }
    Some(out)
}

/// `sqlite3 <db> < <sql>`: the driver's `executescript`.
pub fn build_db(db: &Path, sql: &Path) -> Result<(), String> {
    let input = std::fs::File::open(sql).map_err(|e| format!("{}: {e}", sql.display()))?;
    let status = Command::new("sqlite3")
        .arg(db)
        .stdin(Stdio::from(input))
        .stdout(Stdio::null())
        .status()
        .map_err(|e| format!("sqlite3: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("sqlite3 exited {status}"))
    }
}

/// Sets every IL path in the `--cycle` file's `il` map to [`IL_MTIME`]; a
/// missing or unreadable cycle file sets nothing, as in the driver.
fn pin_il_mtimes(rest: &[String]) {
    let cycle = rest
        .iter()
        .position(|a| a == "--cycle")
        .and_then(|i| rest.get(i + 1).cloned())
        .or_else(|| {
            rest.iter()
                .find_map(|a| a.strip_prefix("--cycle=").map(str::to_owned))
        });
    let Some(doc) = cycle
        .and_then(|c| std::fs::read_to_string(c).ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
    else {
        return;
    };
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(IL_MTIME);
    let paths = doc.get("il").and_then(|v| v.as_object());
    for p in paths
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|v| v.as_str())
    {
        if let Ok(f) = std::fs::File::options().write(true).open(p) {
            let _ = f.set_modified(at);
        }
    }
}
