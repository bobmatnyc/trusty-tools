//! The trial store: where every tracking writer writes until the poller flip.
//!
//! Why: the writers of `track_events.py` (`record`) and `task_tokens.py`
//! (`TokenLedger.save`) are ported now, but nothing may reach the live
//! `tasks.db`, owner queue, dashboard state or IL ledger until the poller
//! switches to Rust (#12292 item 3). A writer that takes a bare path can be
//! pointed at the live file by any caller; one that takes a [`ShadowRoot`]
//! cannot, because every path it hands out sits under `<root>/shadow/`.
//! What: [`ShadowRoot`] (the only source of writer paths, the budget audit
//! log's included) and [`record`]
//! (`track_events.record`: schema ensured, `INSERT OR IGNORE`, through the
//! system `sqlite3` as `commit_hooks::tasks_db` does). No binary and no
//! poller job constructs a `ShadowRoot`; `shadow_writers_are_unreachable_from_entry_points`
//! keeps it that way. The one exception is the dashboard token ledger's
//! own state, which the console reaches through
//! [`super::token_store::dashboard_state_path`].
//! Test: `record_writes_only_under_the_shadow_dir`,
//! `shadow_writers_are_unreachable_from_entry_points`,
//! `shadow_root_count_covers_every_track_file`.
// #12292: W3d1 part 2, the writer guard.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::commit_hooks::tasks_db::{SCHEMA, lit, real};
use crate::process::run_bounded_input;

/// The subdirectory every writer path lives under.
pub const SHADOW_DIR: &str = "shadow";

/// A trial store root: writers get their paths from here and nowhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowRoot {
    dir: PathBuf,
}

impl ShadowRoot {
    /// The trial store under `root` (`<root>/shadow`).
    pub fn new(root: &Path) -> Self {
        Self {
            dir: root.join(SHADOW_DIR),
        }
    }

    /// `<root>/shadow`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The trial `tasks.db`.
    pub fn tasks_db(&self) -> PathBuf {
        self.dir.join("tasks.db")
    }

    /// The trial `task-tokens-state.json`.
    pub fn token_state(&self) -> PathBuf {
        self.dir.join("task-tokens-state.json")
    }

    /// The dashboard token ledger's own state: never the Python ledger's
    /// file, never the `task-tokens` verb's.
    pub fn dashboard_token_state(&self) -> PathBuf {
        self.dir.join("dashboard-task-tokens-state.json")
    }

    /// The trial `task-progress.json` (`task_progress.run`'s state).
    // #12292: W3d1, the progress pass writes only here and under `progress_il`.
    pub fn progress_state(&self) -> PathBuf {
        self.dir.join("task-progress.json")
    }

    /// The trial IL ledger directory the progress pulses go to.
    pub fn progress_il(&self) -> PathBuf {
        self.dir.join("il")
    }

    /// The trial `track-gh.json` status file.
    pub fn track_gh_status(&self) -> PathBuf {
        self.dir.join("track-gh.json")
    }

    /// The trial `task-budget-log.jsonl` ([`super::budget::append_log`]).
    // #12292: the budget audit writer takes its path from here, never a bare path.
    pub fn budget_log(&self) -> PathBuf {
        self.dir.join("task-budget-log.jsonl")
    }

    // #12293: W3d2 writers; each takes its path from here, never a bare path.
    /// The trial `work-driver.jsonl` ([`super::work_driver::step`]).
    pub fn work_driver_log(&self) -> PathBuf {
        self.dir.join("work-driver.jsonl")
    }

    /// The trial `work-driver-state.json`.
    pub fn work_driver_state(&self) -> PathBuf {
        self.dir.join("work-driver-state.json")
    }

    /// The trial `consolidation-due.json` (`goal_reconcile.sync_due_marker`).
    pub fn consolidation_due(&self) -> PathBuf {
        self.dir.join("consolidation-due.json")
    }

    /// The trial dashboard write log: one line per document update a W3d2
    /// port would send to `dashboard-db.py`, applied nowhere.
    pub fn dashboard_writes(&self) -> PathBuf {
        self.dir.join("dashboard-writes.jsonl")
    }

    /// The trial `task-reconcile-push.json`.
    pub fn reconcile_push_state(&self) -> PathBuf {
        self.dir.join("task-reconcile-push.json")
    }

    /// The trial `factory-send.json`.
    pub fn factory_send_state(&self) -> PathBuf {
        self.dir.join("factory-send.json")
    }

    /// The trial `factory-sends.jsonl`.
    pub fn factory_send_log(&self) -> PathBuf {
        self.dir.join("factory-sends.jsonl")
    }

    /// The trial `factory-actions/` directory.
    pub fn factory_actions(&self) -> PathBuf {
        self.dir.join("factory-actions")
    }

    /// The trial `task-compliance.jsonl` (`task_tag.log_miss`).
    pub fn task_compliance(&self) -> PathBuf {
        self.dir.join("task-compliance.jsonl")
    }

    /// The trial `pulse-state.json` (`task_pulse`'s cursor and seen-set).
    pub fn pulse_state(&self) -> PathBuf {
        self.dir.join("pulse-state.json")
    }

    /// The trial `task-pulse-rejects.jsonl`.
    pub fn pulse_rejects(&self) -> PathBuf {
        self.dir.join("task-pulse-rejects.jsonl")
    }

    /// The trial `task-pulse-orphans.jsonl`.
    pub fn pulse_orphans(&self) -> PathBuf {
        self.dir.join("task-pulse-orphans.jsonl")
    }

    // #12299: W4b slice 5, the feed writers take their paths from here too.
    /// The trial `dashboard-feed.json` (`dashboard_feed.py --out`).
    pub fn dashboard_feed(&self) -> PathBuf {
        self.dir.join("dashboard-feed.json")
    }

    /// The trial dashboard store the feeds write documents to.
    pub fn owner_queue(&self) -> PathBuf {
        self.dir.join("owner-queue")
    }

    /// The trial `board-feed-state.json` (`board_feed.py --state`).
    pub fn board_feed_state(&self) -> PathBuf {
        self.dir.join("board-feed-state.json")
    }
}

/// One `events` row as `track_events.record` takes it.
#[derive(Debug, Clone, PartialEq)]
pub struct EventRow<'a> {
    /// `commit`, `pr`, `ci`, ...
    pub kind: &'a str,
    /// Epoch seconds of the event.
    pub ts: f64,
    /// `real` (stored 1 or 0).
    pub real: bool,
    /// `id@MMDD`, a bare id, or none.
    pub task: Option<&'a str>,
    /// `stamp` or `inferred`.
    pub src: &'a str,
    /// The `ref` column.
    pub reference: &'a str,
    /// The `msg_id` column (`''` when absent).
    pub msg_id: &'a str,
    /// The `session` column.
    pub session: Option<&'a str>,
}

/// A SQL literal or `NULL`.
fn opt(v: Option<&str>) -> String {
    v.map_or_else(|| "NULL".to_owned(), lit)
}

/// `track_events.record(...)` into the trial `tasks.db`: `Ok(true)` for a
/// new row, `Ok(false)` for a duplicate (`UNIQUE(kind, ref, msg_id, ts)`).
///
/// # Errors
/// The failure text when the directory, `sqlite3` or the write fails (the
/// script answered `False`; see the changelog fragment).
pub fn record(shadow: &ShadowRoot, row: &EventRow<'_>, now: f64) -> Result<bool, String> {
    let db = shadow.tasks_db();
    std::fs::create_dir_all(shadow.dir())
        .map_err(|e| format!("{}: {e}", shadow.dir().display()))?;
    let script = format!(
        "{SCHEMA}INSERT OR IGNORE INTO events (ts, ingested, kind, real, task, session, msg_id, ref, src) VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {});\nSELECT changes();\n",
        real(row.ts),
        real(now),
        lit(row.kind),
        i32::from(row.real),
        opt(row.task),
        opt(row.session),
        lit(row.msg_id),
        lit(row.reference),
        lit(row.src)
    );
    let mut cmd = Command::new("sqlite3");
    cmd.args(["-batch", "-noheader", "-cmd", ".timeout 5000"])
        .arg(&db);
    let done = crate::commit_hooks::checked(
        "sqlite3",
        run_bounded_input(cmd, Some(script.into_bytes()), Duration::from_secs(10)),
    )?;
    Ok(String::from_utf8_lossy(&done.stdout).trim() == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `.rs` file under `dir`, recursively.
    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                rust_files(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    #[test]
    fn shadow_writers_are_unreachable_from_entry_points() {
        // #12292 item 3: until the poller flip, only `tasks::track` itself
        // (and its tests) may name the trial store or its writers.
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        let track = src.join("tasks").join("track");
        // #12292: the one shipping entry point to the writers is the
        // `trusty-architect-tasks` binary, through `tasks::track::cli`, whose
        // verbs take every writer path from `cli::shadow_of` (see
        // `cli_writes_only_under_the_shadow_dir`).
        let tasks_bin = src.join("bin").join("trusty-architect-tasks.rs");
        // #12294: ilsync is unwired until the W3e cutover (see
        // `ilsync_is_unreachable_from_live_entry_points`); remove this entry at cutover.
        let ilsync = src.join("ilsync");
        let writers = [
            "ShadowRoot",
            "track::shadow",
            "save_shadow",
            "budget::append_log",
            "progress_run",
            "write_status",
            "ingest_db",
            "track::ingest",
            "Ingest::new",
            "Db::connect",
            "shadow_of",
            // #12293: the W3d2 writers.
            "track::factory",
            "factory_send::",
            "record_dash_writes",
            "auto_send",
            "send_text",
            "CuePorts",
            "track::tag_relay",
            "tag_relay::",
            "log_miss",
            "relay_check",
            "track::pulse",
            "pulse_run",
            "cli_w3d2",
            "track::steer",
            "record_writes",
            "track::goal_reconcile",
            "record_notes",
            "sync_due_marker",
            "track::work_driver",
            "work_driver::",
            "track::reconcile",
            "drive_io",
        ];
        // #12301 wire-3f: the live factory step is the one poller file that may
        // name the cue writers, and only these of the list.
        let live = src.join("poller/steps/ledger_factory_live.rs");
        let offenders: Vec<String> = files
            .iter()
            .filter(|p| !p.starts_with(&track))
            .filter(|p| !p.starts_with(&ilsync))
            .filter(|p| {
                // #12292: an unreadable source fails the guard, never passes it.
                let t = std::fs::read_to_string(p)
                    .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
                writers
                    .iter()
                    .filter(|w| **p != live || !LIVE_FACTORY_MAY_NAME.contains(w))
                    .any(|w| t.contains(w))
                    || (t.contains("tasks::track::cli") && **p != tasks_bin)
            })
            .map(|p| p.display().to_string())
            .collect();
        assert!(files.len() > 50, "the walk found the sources");
        assert!(offenders.is_empty(), "live callers: {offenders:?}");
        // #12301 wire-3c: the poller reaches `track` only through `overdue`,
        // which names no cue writer and runs the factory check with write=false.
        let overdue = std::fs::read_to_string(track.join("overdue.rs")).expect("overdue.rs");
        for w in ["send_text", "auto_send", "record_dash_writes", "CuePorts"] {
            assert!(!overdue.contains(w), "overdue.rs names the writer {w}");
        }
        let calls: Vec<&str> = overdue.split("factory::check(").skip(1).collect();
        assert!(!calls.is_empty(), "overdue.rs runs the factory check");
        for call in calls {
            let args = call.split(')').next().unwrap_or_default();
            let last = args.trim_end().trim_end_matches(',').trim_end();
            assert!(
                last.ends_with("false"),
                "factory::check is called with write=false: {args:?}"
            );
        }
        let bin = std::fs::read_to_string(&tasks_bin).expect("the tasks binary");
        assert!(
            bin.contains("tasks::track::cli::{Deps, run}"),
            "the binary runs the cli only"
        );
        // #12292: counted over every file of `tasks::track`, not cli.rs only.
        assert_eq!(
            shadow_root_constructions(&track),
            vec![(track.join("cli.rs"), 1)],
            "one trial root, in shadow_of"
        );
    }

    /// What the live factory step names besides `send_text`'s caller.
    const LIVE_FACTORY_MAY_NAME: [&str; 5] = [
        "track::factory",
        "factory_send::",
        "auto_send",
        "CuePorts",
        "drive_io",
    ];

    /// #12301 wire-3f: no second file can type a cue, the exception is in use
    /// (a stale one would hide a new caller), and only the ledger steps build
    /// the step.
    #[test]
    fn factory_live_is_the_only_poller_file_naming_the_cue_writers() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        let naming = |words: &[&str], skip: &Path| -> Vec<PathBuf> {
            let mut v: Vec<PathBuf> = files
                .iter()
                .filter(|p| !p.starts_with(skip))
                .filter(|p| {
                    let t = std::fs::read_to_string(p)
                        .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
                    words.iter().any(|w| t.contains(w))
                })
                .cloned()
                .collect();
            v.sort();
            v
        };
        let steps = src.join("poller/steps");
        let live = steps.join("ledger_factory_live.rs");
        for w in LIVE_FACTORY_MAY_NAME {
            let got = naming(&[w], &src.join("tasks/track"));
            assert_eq!(got, std::slice::from_ref(&live), "{w}");
        }
        // Split, so that this file does not hold the text it looks for.
        let users = naming(&[concat!("factory_live", "(live,")], &live);
        assert_eq!(users, [steps.join("ledger_fleet.rs")]);
        let makers = naming(&[concat!("FactoryLive", "::new(")], &live);
        assert_eq!(makers, [steps.join("ledger_cycle.rs")]);
    }

    /// Every file under `track` whose non-test code constructs a
    /// [`ShadowRoot`], with the count; a file's text from its first
    /// `#[cfg(test)]` on is test code and is not counted.
    fn shadow_root_constructions(track: &Path) -> Vec<(PathBuf, usize)> {
        let mut files = Vec::new();
        rust_files(track, &mut files);
        files.sort();
        files
            .into_iter()
            .filter_map(|p| {
                let t = std::fs::read_to_string(&p)
                    .unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
                let code = t.split("#[cfg(test)]").next().unwrap_or_default();
                let n = code.matches("ShadowRoot::new(").count();
                (n > 0).then_some((p, n))
            })
            .collect()
    }

    #[test]
    fn shadow_root_count_covers_every_track_file() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let w = |rel: &str, text: &str| {
            let p = tmp.path().join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(p, text).expect("write");
        };
        w("cli.rs", "fn a() { ShadowRoot::new(x) }\n");
        w("deep/other.rs", "fn b() { ShadowRoot::new(y) }\n");
        w(
            "tested.rs",
            "fn c() {}\n#[cfg(test)]\nmod tests { fn t() { ShadowRoot::new(z); } }\n",
        );
        assert_eq!(
            shadow_root_constructions(tmp.path()),
            vec![
                (tmp.path().join("cli.rs"), 1),
                (tmp.path().join("deep/other.rs"), 1)
            ],
            "a constructor outside cli.rs is counted; test code is not"
        );
    }

    #[test]
    fn record_writes_only_under_the_shadow_dir() {
        let tmp = tempfile::tempdir().expect("temp dir");
        let shadow = ShadowRoot::new(tmp.path());
        assert!(shadow.tasks_db().starts_with(tmp.path().join(SHADOW_DIR)));
        assert!(
            shadow
                .token_state()
                .starts_with(tmp.path().join(SHADOW_DIR))
        );
        assert!(shadow.budget_log().starts_with(tmp.path().join(SHADOW_DIR)));
        assert!(
            shadow
                .dashboard_token_state()
                .starts_with(tmp.path().join(SHADOW_DIR))
        );
        let row = EventRow {
            kind: "pr",
            ts: 1_795_169_700.5,
            real: true,
            task: Some("aq-T0b@1120"),
            src: "stamp",
            reference: "acme/app#7",
            msg_id: "OPEN",
            session: None,
        };
        // Needs the host `sqlite3`, as `commit_hooks::tasks_db` does.
        let first = record(&shadow, &row, 1_795_170_000.0).expect("sqlite3 write");
        assert!(first, "a new row");
        assert_eq!(
            record(&shadow, &row, 1_795_170_001.0),
            Ok(false),
            "duplicate"
        );
        let names: Vec<String> = std::fs::read_dir(tmp.path())
            .expect("read")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![SHADOW_DIR.to_owned()],
            "nothing outside shadow/"
        );
    }
}
