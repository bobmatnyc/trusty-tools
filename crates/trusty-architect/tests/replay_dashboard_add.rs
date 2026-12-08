//! #12029 P2i: the `dashboard_add.py` and `dashboard_remind.py` recordings replay clean against the port.
//!
//! Recorded from the frozen Python (architect `0fbbc81eed`) through
//! `dashboard_add/driver.py`: each case runs the server's handler after its
//! guard, with every ledger answer scripted in the case list (ruling Q4)
//! and every ledger call printed, so the replay asserts the port's `datg`
//! argv and batch input call for call. `examples/replay_port.rs
//! dashboard_add` runs the library's mirror. The new item's fixed session
//! name is a fleet session name, so the recordings hold the recorder's
//! `session-1` token in its place ([`SESSION_TOKEN`]); [`restore`] puts the
//! name back before the replay compares. Every write lands under the root.

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::time::Duration;

use trusty_architect::replay::{Recording, Target, load, replay};

mod replay_support;

/// The recorder's token for the item's `session` (`--session` at record time).
const SESSION_TOKEN: &str = "session-1";

/// The fixed session `new_item` writes.
fn session_name() -> String {
    ["tm", "architect"].join("-")
}

fn raw_fixtures() -> Vec<(String, Recording)> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay/dashboard_add");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let rec = load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        out.push((name, rec));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The recording with the session token turned back into the name the port writes.
fn restore(mut rec: Recording) -> Recording {
    let name = session_name();
    rec.stdout = rec.stdout.replace(SESSION_TOKEN, &name);
    for v in rec.writes.values_mut().flatten() {
        *v = v.replace(SESSION_TOKEN, &name);
    }
    rec
}

#[test]
fn dashboard_add_recordings_replay_clean_against_the_port() {
    let target = Target {
        program: replay_support::build_example("replay_port"),
        prefix: vec!["dashboard_add".to_owned()],
    };
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let recs = raw_fixtures();
    let names: Vec<&str> = recs.iter().map(|(n, _)| n.as_str()).collect();
    for want in [
        "cases-add.json",
        "cases-goal.json",
        "cases-item.json",
        "cases-remind.json",
        "driver-usage.json",
    ] {
        assert!(names.contains(&want), "no {want}");
    }
    let mut failed = Vec::new();
    for (name, rec) in recs {
        let rec = restore(rec);
        let found = replay(&rec, &target, &parent, Duration::from_secs(120)).unwrap();
        if !found.is_empty() {
            failed.push(format!("{name}: {found:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// Every ledger answer the cases script is taken, and each call's argv is
/// the one the case expects (the driver prints `argv mismatch` otherwise).
#[test]
fn recorded_ledger_calls_match_their_scripted_argv() {
    for (name, rec) in raw_fixtures() {
        assert!(!rec.stdout.contains("argv mismatch"), "{name}");
        assert!(!rec.stdout.contains("  unused "), "{name}");
    }
    let remind = raw_fixtures()
        .into_iter()
        .find(|(n, _)| n == "cases-remind.json")
        .unwrap()
        .1;
    // AC3: a snooze is one `datg batch` call carrying both ops.
    let snooze = remind
        .stdout
        .lines()
        .filter(|l| l.contains("\"op\": \"remind_done\"") && l.contains("\"op\": \"remind\","))
        .count();
    assert!(snooze >= 4, "{snooze} snooze batches");
}

fn inside_sandbox(path: &str) -> bool {
    Path::new(path)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

#[test]
fn p2i_recordings_write_only_under_the_root_and_hold_no_session_name() {
    let name = session_name();
    for (file, rec) in raw_fixtures() {
        for path in rec.writes.keys() {
            assert!(inside_sandbox(path), "{file}: {path}");
        }
        assert!(!rec.stdout.contains(&name), "{file}");
        assert!(
            !rec.files.keys().any(|k| k.starts_with("schemas/")),
            "{file}"
        );
    }
}
