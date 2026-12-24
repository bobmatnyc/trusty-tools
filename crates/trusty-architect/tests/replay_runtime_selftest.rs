//! #12087: the `runtime_selftest.py` recordings replay clean against the port.
//!
//! Recorded by `fixtures/replay/gen_runtime_selftest.py` from the frozen
//! script through `runtime_selftest/driver.py`; `examples/replay_port/selftest.rs`
//! mirrors the driver and names the sandbox root as the canary root. A clean
//! replay compares stdout, stderr, the exit code, every written file (the
//! state file, both canary stores) and the `ps` calls. Needs `sqlite3` and
//! `python3` on `/usr/bin:/bin`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use trusty_architect::replay::{Target, load, replay};

mod golden_source;
mod replay_support;

#[test]
fn runtime_selftest_recordings_replay_clean_against_the_port() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay/runtime_selftest");
    let target = Target {
        program: replay_support::build_example("replay_port"),
        prefix: vec!["runtime_selftest".to_owned()],
    };
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let (mut names, mut failed) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let rec = load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let found = replay(&rec, &target, &parent, Duration::from_secs(60)).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !found.is_empty() {
            let lines: Vec<String> = found.iter().map(ToString::to_string).collect();
            failed.push(format!("{name}: {}", lines.join("; ")));
        }
        names.push(name);
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    names.sort();
    assert_eq!(
        names,
        [
            "all-ok-no-state.json",
            "all-ok.json",
            "bad-arg.json",
            "canary-apply-raises.json",
            "canary-item-stays-open.json",
            "canary-no-ledger.json",
            "canary-nothing-applied.json",
            "empty-checkout.json",
            "empty-tables.json",
            "factory-crashes-on-a-list.json",
            "help.json",
            "http-204-and-no-reply.json",
            "http-bad-replies.json",
            "http-refused.json",
            "inbox-old-mcp-and-no-twin.json",
            "ledger-spec-crash.json",
            "ledger-spec-failures.json",
            "old-data.json",
            "only-empty-writes-state.json",
            "only-missing-value.json",
            "only-unknown-name.json",
            "poller-no-state-file.json",
            "poller-none.json",
            "poller-stale-shadow-marker.json",
            "state-dir-is-a-file.json",
        ]
    );
}

#[test]
fn runtime_selftest_recordings_name_their_source() {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/runtime_selftest/source.json");
    let text = std::fs::read_to_string(p).expect("source.json");
    let source: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(
        golden_source::source_problems(&source),
        Vec::<String>::new()
    );
}
