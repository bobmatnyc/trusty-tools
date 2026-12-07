//! #12294 W3e-2: the il-cron departures that fail closed.
//!
//! The script reads a broken cron state or schedule as `{}`, runs a job
//! whose `due` does not parse at once, treats a bad `every` as a one-shot,
//! skips a state size it cannot read and counts an unreadable log as zero,
//! and always exits 0. Each test below shows the port refusing instead.

use std::path::{Path, PathBuf};

use trusty_architect::SystemClock;
use trusty_architect::ilcron::cli::{Deps, paths, run};
use trusty_architect::spec_drift::Outcome;

const NOW: &str = "2026-10-17T06:00:00Z";

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl World {
    fn new(sched: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        std::fs::write(
            root.join("job.sh"),
            format!("printf 'ran\\n' >> {}/calls.log\n", root.display()),
        )
        .expect("job");
        let w = World { _dir: dir, root };
        w.write(
            "sched.json",
            &sched.replace("<W>", &w.root.to_string_lossy()),
        );
        w
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(p, text).expect("write");
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn run(&self, args: &[&str]) -> Outcome {
        let w = self.root.to_string_lossy().into_owned();
        let env: Vec<(String, String)> = [
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("IL_SCHEDULE", format!("{w}/sched.json")),
            ("IL_CRON_STATE", format!("{w}/inbox/il-cron-state.json")),
            ("IL_BRIEFS_DIR", format!("{w}/briefs")),
            ("DATG_CMD", "/usr/bin/true".to_owned()),
            ("IL_ARCHIVE_CMD", "/usr/bin/true".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let lookup = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let deps = Deps {
            clock: &SystemClock,
            env: &lookup,
            environ: &env,
            checkout: None,
            datg: Vec::new(),
            archive: Vec::new(),
        };
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        run(&args, &deps)
    }
}

const JOB: &str =
    r#"{"jobs": [{"name": "nightly", "every": "1h", "command": "/bin/sh <W>/job.sh"}]}"#;

fn ran(w: &World) -> bool {
    w.path("calls.log").exists()
}

fn state(w: &World) -> Option<String> {
    std::fs::read_to_string(w.path("inbox/il-cron-state.json")).ok()
}

/// Why: #12294: a cron state that does not load must not reset every job and be overwritten.
/// What: `{not json` as the state: exit 1, one `StateUnreadable` alert, no job
/// run, the file unchanged; `--list` exits 1 too.
/// Test: this test.
#[test]
fn a_corrupt_cron_state_fails_closed() {
    let w = World::new(JOB);
    w.write("inbox/il-cron-state.json", "{not json");
    let out = w.run(&["--now", NOW]);
    assert_eq!(out.code, 1);
    assert!(
        out.stdout
            .starts_with("ALERT il-cron|error|StateUnreadable: "),
        "{}",
        out.stdout
    );
    assert!(!ran(&w));
    assert_eq!(state(&w).as_deref(), Some("{not json"));
    let list = w.run(&["--list"]);
    assert_eq!(list.code, 1);
    assert!(list.stdout.is_empty());
}

/// Why: #12294: a schedule that does not load must not stamp the cycle as done.
/// What: a truncated schedule: exit 1, one `ScheduleUnreadable` alert, no state written.
/// Test: this test.
#[test]
fn a_corrupt_schedule_fails_closed() {
    let w = World::new(r#"{"jobs": ["#);
    let out = w.run(&["--now", NOW]);
    assert_eq!(out.code, 1);
    assert!(
        out.stdout
            .starts_with("ALERT il-cron|error|ScheduleUnreadable: "),
        "{}",
        out.stdout
    );
    assert_eq!(state(&w), None);
}

/// Why: #12294: a `due` or `every` that does not parse must not run the job now or once.
/// What: each runs nothing, alerts `il-cron|nightly|config|<hour>` and exits 1.
/// Test: this test.
#[test]
fn a_bad_due_or_every_is_not_run() {
    for (key, value) in [("due", "next tuesday"), ("every", "weekly")] {
        let w = World::new(&format!(
            r#"{{"jobs": [{{"name": "nightly", "{key}": "{value}", "command": "/bin/sh <W>/job.sh"}}]}}"#
        ));
        let out = w.run(&["--now", NOW]);
        assert_eq!(out.code, 1, "{key}");
        assert!(
            out.stdout
                .starts_with("ALERT il-cron|nightly|config|2026-10-17T06: job nightly not run: "),
            "{}",
            out.stdout
        );
        assert!(!ran(&w), "{key}");
    }
}

/// Why: #12294: a state size that cannot be read must not pass `size-check`.
/// What: an entry whose `state_path` runs through a regular file (ENOTDIR):
/// the job fails and the size alert names the entry.
/// Test: this test.
#[test]
fn an_unreadable_state_size_fails_size_check() {
    let w = World::new(
        r#"{"sessions": [{"name": "tm-a", "project": "<W>/pa", "state_path": "<W>/flat/state.json"}],
            "jobs": [{"name": "size-check"}]}"#,
    );
    w.write("flat", "a file, not a directory");
    let out = w.run(&["--now", NOW]);
    assert!(out.stdout.contains("ALERT il-cron|size|"), "{}", out.stdout);
    assert!(
        out.stdout.contains("tm-a size unreadable"),
        "{}",
        out.stdout
    );
    assert!(state(&w).expect("state").contains("\"fails\": 1"));
}

/// Why: #12294: an unreadable `log.jsonl` must not read as zero events in the rescore brief.
/// What: `log.jsonl` is a directory: `pilot-rescore` fails and writes no brief.
/// Test: this test.
#[test]
fn an_unreadable_log_fails_pilot_rescore() {
    let w = World::new(
        r#"{"sessions": [{"name": "tm-a", "project": "<W>/pa"}], "jobs": [{"name": "pilot-rescore"}]}"#,
    );
    w.write("pa/.trusty-mpm/datg/state.json", "{}");
    std::fs::create_dir_all(w.path("pa/.trusty-mpm/datg/log.jsonl")).expect("mkdir");
    let out = w.run(&["--now", NOW]);
    assert!(!out.stdout.contains("pilot rescore done"), "{}", out.stdout);
    assert!(!Path::new(&w.path("briefs")).exists());
    assert!(state(&w).expect("state").contains("fail: cannot read "));
}

/// Why: #12294: a missing schedule must not stamp the cycle as done.
/// What: no `sched.json`: exit 1, one `ScheduleMissing` alert; an absent state
/// is not created and a present one is unchanged.
/// Test: this test.
#[test]
fn a_missing_schedule_alerts_and_writes_no_state() {
    let w = World::new(JOB);
    std::fs::remove_file(w.path("sched.json")).expect("rm");
    let out = w.run(&["--now", NOW]);
    assert_eq!(out.code, 1, "{}{}", out.stdout, out.stderr);
    assert!(
        out.stdout
            .starts_with("ALERT il-cron|error|ScheduleMissing: "),
        "{}",
        out.stdout
    );
    assert_eq!(state(&w), None);
    w.write(
        "inbox/il-cron-state.json",
        r#"{"jobs": {}, "last_cycle": 5.0}"#,
    );
    let again = w.run(&["--now", NOW]);
    assert_eq!(again.code, 1);
    assert_eq!(
        state(&w).as_deref(),
        Some(r#"{"jobs": {}, "last_cycle": 5.0}"#)
    );
    assert!(!ran(&w));
}

/// Why: #12433 (bundled #10571): il-cron keeps its state in the poller's
/// inbox, `ARCHITECT_INBOX_DIR`, before `SUPERVISOR_INBOX_DIR`.
/// What: the state path under each precedence rung; `IL_CRON_STATE` still wins
/// and an empty `ARCHITECT_INBOX_DIR` counts as unset.
/// Test: this test.
#[test]
fn architect_inbox_dir_outranks_supervisor_inbox_dir_for_il_cron() {
    let root = Path::new("/srv/arch");
    let state = |vars: &[(&str, &str)]| {
        let env = |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        };
        let d = Deps {
            clock: &SystemClock,
            env: &env,
            environ: &[],
            checkout: Some(root),
            datg: Vec::new(),
            archive: Vec::new(),
        };
        paths(&d).map(|p| p.state).map_err(|o| o.stderr)
    };
    let both = [
        ("ARCHITECT_INBOX_DIR", "/a"),
        ("SUPERVISOR_INBOX_DIR", "/s"),
    ];
    assert_eq!(state(&both), Ok(PathBuf::from("/a/il-cron-state.json")));
    let empty = [("ARCHITECT_INBOX_DIR", ""), ("SUPERVISOR_INBOX_DIR", "/s")];
    assert_eq!(state(&empty), Ok(PathBuf::from("/s/il-cron-state.json")));
    assert_eq!(
        state(&[]),
        Ok(PathBuf::from("/srv/arch/inbox/il-cron-state.json"))
    );
    let named = [("IL_CRON_STATE", "/x.json"), ("ARCHITECT_INBOX_DIR", "/a")];
    assert_eq!(state(&named), Ok(PathBuf::from("/x.json")));
}
