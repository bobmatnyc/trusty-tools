//! `token_watch.session_names` against the 052219389e freeze goldens (#12294 C4a).
//!
//! Each case of `tests/fixtures/token_names/golden.json` (recorded by `gen.py` there) is rebuilt as
//! a temp registry and the port's `session_names(dir, live)` must equal the freeze's map: a registry
//! name cut at 23 characters is restored when exactly one live tmux session starts with it, and
//! kept when none, two, or itself is live (architect e9549f0413).

use std::collections::BTreeMap;

use serde_json::Value;
use trusty_architect::poller::token::{live_tmux_sessions, session_names};
use trusty_architect::{FakeTmux, ScriptedTmux};

mod golden_source;

fn golden() -> Value {
    let p = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/token_names/golden.json"
    );
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("golden JSON")
}

#[test]
fn token_names_golden_records_its_source() {
    assert_eq!(
        golden_source::source_problems(&golden()),
        Vec::<String>::new()
    );
}

/// Each case's sessionId-to-name map must equal the freeze's.
#[test]
fn session_names_match_the_freeze_goldens() {
    let g = golden();
    let mut failed = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let dir = tempfile::tempdir().expect("tempdir");
        for (i, entry) in case["registry"]
            .as_array()
            .expect("registry")
            .iter()
            .enumerate()
        {
            let doc = serde_json::json!({"sessionId": entry[0], "tmux": entry[1]});
            std::fs::write(dir.path().join(format!("{i}.json")), doc.to_string()).expect("write");
        }
        let live: Vec<String> = case["live"]
            .as_array()
            .expect("live")
            .iter()
            .map(|v| v.as_str().expect("live name").to_owned())
            .collect();
        let want: BTreeMap<String, String> =
            serde_json::from_value(case["expect"].clone()).expect("expect");
        let got = session_names(dir.path(), &live);
        if got != want {
            failed.push(format!("{}: got {got:?}, want {want:?}", case["name"]));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}

/// The live list is `tmux list-sessions -F #{session_name}`, blank lines dropped; a failed call is empty.
#[test]
fn live_tmux_sessions_reads_list_sessions_and_fails_empty() {
    let tmux = ScriptedTmux::new().script("list-sessions", " tm-a \n\ntm-b\n");
    assert_eq!(live_tmux_sessions(&tmux), ["tm-a", "tm-b"]);
    assert_eq!(
        tmux.calls(),
        [vec!["list-sessions", "-F", "#{session_name}"]]
    );
    let down = ScriptedTmux::new().fail("list-sessions", "no server running");
    assert!(live_tmux_sessions(&down).is_empty());
    assert!(live_tmux_sessions(&FakeTmux::new()).is_empty());
}
