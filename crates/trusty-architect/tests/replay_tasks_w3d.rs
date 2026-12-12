//! #12471 item e, the #12293 AC1 replay clause: recordings of the frozen
//! Python task scripts of W3d2 and W3d3, on synthetic transcript
//! (`pm-messages.jsonl`), `tasks.db` (`tasks.sql`) and store inputs, replay
//! clean against the port in stdout, stderr, exit code and written files.
//!
//! Each script ran through the `driver.py` in its fixture directory, which
//! `examples/replay_port/tasks_w3d.rs` mirrors; `gen_tasks_w3d.py` records
//! them. Every case list names its failure paths (a bad id, a missing input,
//! a refused action or a usage error).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use trusty_architect::replay::{Target, load, replay};

mod replay_support;

/// Replays every recording in `fixtures/replay/<script>` against
/// `replay_port <script>`; returns the sorted file names. Every differing
/// recording is reported, not only the first.
fn replay_all(script: &str) -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/replay")
        .join(script);
    let target = Target {
        program: replay_support::build_example("replay_port"),
        prefix: vec![script.to_owned()],
    };
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let (mut names, mut bad) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let rec = load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let found = replay(&rec, &target, &parent, Duration::from_secs(30)).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !found.is_empty() {
            let lines: Vec<String> = found.iter().map(ToString::to_string).collect();
            bad.push(format!("{name}: {}", lines.join("; ")));
        }
        names.push(name);
    }
    assert!(bad.is_empty(), "{script}:\n{}", bad.join("\n"));
    names.sort();
    names
}

#[test]
fn task_tag_recordings_replay_clean_against_the_port() {
    // Failure paths (#12897): a refused task-assign relay (exit 3) under
    // `[pm] task_ref_mode = "refuse"`, a dashboard id, and the text that no
    // longer exempts (`URGENT`, a voice marker); a malformed config and each
    // removed setting are named. #13308: no config, or a malformed one,
    // refuses (the default); the warn cases set `task_ref_mode = "warn"`.
    assert_eq!(
        replay_all("task_tag"),
        [
            "has-tag-dash.json",
            "has-tag-il.json",
            "has-tag-none.json",
            "relay-bad-config.json",
            "relay-dash-id.json",
            "relay-no-config.json",
            "relay-no-task.json",
            "relay-other-kind.json",
            "relay-owner.json",
            "relay-refuse-config.json",
            "relay-removed-env.json",
            "relay-removed-file.json",
            "relay-tagged.json",
            "relay-urgent-text.json",
            "relay-urgent.json",
            "relay-voice.json",
            "relay-warn-appends.json",
            "relay-warn.json",
        ]
    );
}

#[test]
fn task_steer_recordings_replay_clean_against_the_port() {
    // Failure paths: an unknown id, a closed task, a `--by` with no value,
    // and (#12294, freeze 2b2096bf06) a refused update that names the task.
    assert_eq!(
        replay_all("task_steer"),
        [
            "add-blank-text.json",
            "add-by-id-by.json",
            "add-by-il.json",
            "add-by-task.json",
            "add-closed-task.json",
            "add-env-root.json",
            "add-long-text.json",
            "add-repeat-newest.json",
            "add-unknown-id.json",
            "add-write-refused.json",
            "by-without-value.json",
            "too-few-args.json",
        ]
    );
}

#[test]
fn task_reconcile_recordings_replay_clean_against_the_port() {
    // Failure paths: a missing db, a db without usage columns, a missing
    // ledger, and argparse errors.
    assert_eq!(
        replay_all("task_reconcile"),
        [
            "bad-cmd.json",
            "bad-int.json",
            "db-without-usage.json",
            "missing-db.json",
            "push-dry-run.json",
            "push-throttled.json",
            "push.json",
            "rollup-json.json",
            "rollup-text.json",
            "set-est-needs-values.json",
            "set-est-no-ledger.json",
            "set-est.json",
            "show-not-in-ledger.json",
            "show-task.json",
            "unattributed.json",
        ]
    );
}

#[test]
fn goal_reconcile_recordings_replay_clean_against_the_port() {
    // Failure paths: an unknown goal in the note file, `--apply` without
    // one, a missing IL, and an unknown argument.
    assert_eq!(
        replay_all("goal_reconcile"),
        [
            "apply-clears-marker.json",
            "apply-notes.json",
            "apply-unknown-goal.json",
            "apply-without-note-file.json",
            "bad-arg.json",
            "il-missing.json",
            "no-tmux-server.json",
            "read.json",
        ]
    );
}

#[test]
fn factory_tasks_recordings_replay_clean_against_the_port() {
    // Failure paths: a bad cadence and a missing command (argparse usage).
    assert_eq!(
        replay_all("factory_tasks"),
        [
            "check-root.json",
            "check.json",
            "seed-bad-cadence.json",
            "seed-dry-run-2x.json",
            "seed-dry-run-ids.json",
            "seed-dry-run-no-log.json",
            "seed-dry-run.json",
            "usage-no-cmd.json",
        ]
    );
}

#[test]
fn work_driver_recordings_replay_clean_against_the_port() {
    // Failure paths: a missing cycle file, a bad pane, no `--cycle`.
    assert_eq!(
        replay_all("work_driver"),
        [
            "bad-pane.json",
            "band-closed.json",
            "cap-alert.json",
            "dry-run.json",
            "missing-cycle.json",
            "multi-gates.json",
            "multi-no-capacity.json",
            "no-cycle-arg.json",
            "projection-high.json",
            "projection-unknown.json",
            "repeat-episode.json",
            "rig-skip-and-owner.json",
            "send-cycle.json",
        ]
    );
}

#[test]
fn task_pulse_recordings_replay_clean_against_the_port() {
    // Failure paths: a bad verb and a bad `--hours`.
    assert_eq!(
        replay_all("task_pulse"),
        [
            "bad-hours.json",
            "bad-verb.json",
            "compliance-json.json",
            "compliance-text.json",
            "dash-root-env.json",
            "signals-dry-run-no-log.json",
            "signals-dry-run.json",
            "signals.json",
            "stale-json.json",
            "stale-none.json",
            "stale-text.json",
            "status-empty.json",
            "status.json",
            "wip-json.json",
            "wip-text.json",
        ]
    );
}
