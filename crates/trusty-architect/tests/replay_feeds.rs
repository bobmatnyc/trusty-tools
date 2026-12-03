//! #12299 W4b slice 5, the #12032 replay criterion: recordings of the frozen
//! `dashboard_feed.py` and `board_feed.py`, on synthetic transcript, token
//! watcher, usage ledger, rig and store inputs (every `gh` call a fake),
//! replay clean against the port in stdout, stderr, exit code and written
//! files.
//!
//! Each script ran through the `driver.py` in its fixture directory, which
//! `examples/replay_port/tasks_w3d.rs` mirrors (`trusty-architect-tasks
//! dashboard-feed` / `board-feed` on the sandbox root); `gen_feeds.py`
//! records them. Each case list names its failure paths.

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
fn dashboard_feed_recordings_replay_clean_against_the_port() {
    // Failure paths: an unreadable and a malformed live file, a missing and
    // an unreadable ledger, a wrong-shape watcher state (exit 1), a bad
    // argument (exit 2).
    assert_eq!(
        replay_all("dashboard_feed"),
        [
            "accounts-drop-stale.json",
            "bad-arg.json",
            "defaults-config-dir.json",
            "empty.json",
            "full-live.json",
            "help.json",
            "inbox-env.json",
            "ledger-explicit-missing.json",
            "ledger-is-dir.json",
            "live-bad-json.json",
            "live-missing.json",
            "no-live.json",
            "out-relative.json",
            "state-not-object.json",
            "store-explicit.json",
        ]
    );
}

#[test]
fn board_feed_recordings_replay_clean_against_the_port() {
    // Failure paths: a gh failure mid-run (one board not read), a budget
    // under the floor, a failed budget read, a wrong-shape state (the
    // `ERROR` line), a bad argument (exit 2).
    assert_eq!(
        replay_all("board_feed"),
        [
            "bad-arg.json",
            "boards-not-object.json",
            "budget-gh-fails.json",
            "budget-low.json",
            "dry-run.json",
            "due-remote.json",
            "force-first-sight.json",
            "force-moves.json",
            "help.json",
            "no-rig.json",
            "not-due.json",
            "sleeping.json",
            "state-explicit.json",
        ]
    );
}
