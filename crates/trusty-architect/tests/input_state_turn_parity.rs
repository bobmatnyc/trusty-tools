//! #12433: the input-state port against the Architect checkout's `input-state.py`.
//!
//! Why: per #12433, the Architect checkout is the truth
//! for input-state, and a pane showing a running turn reads `busy`,
//! never idle: an idle reading lets a send land in a running turn.
//! What: `fixtures/input_state/gen.py` ran the freeze's `input-state.py` (the
//! same blob as the checkout HEAD) over synthetic captures; each case's
//! `classify`, `classify_turn` and CLI line must match the port.
//! The verb-only regression is `a_running_turn_reads_busy_never_empty`
//! (tests/input_state_busy_regression.rs).
//! Test: this file.

mod golden_source;

use std::fs;
use std::path::Path;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::verbs::{self, InputTarget};
use trusty_architect::{InputState, ScriptedTmux, classify_input, classify_turn};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn golden() -> Result<Value, Box<dyn std::error::Error>> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/input_state/golden.json");
    Ok(serde_json::from_str(&fs::read_to_string(p)?)?)
}

/// The CLI line `tm architect input-state =tm-fixture:` prints for `capture`.
fn cli(capture: &str) -> Result<String, Box<dyn std::error::Error>> {
    let tmux = ScriptedTmux::new().script("capture-pane", capture);
    let out = verbs::input_state(&tmux, &[InputTarget::parse("=tm-fixture:")?]);
    if let Some(e) = out.error {
        return Err(e.to_string().into());
    }
    Ok(out.stdout)
}

#[test]
fn input_state_turn_matches_checkout_golden() -> TestResult {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(
        g["checkout"]["same_blobs"], true,
        "the checkout HEAD must hold the freeze's blobs"
    );
    let cases = g["cases"].as_array().ok_or("no cases")?;
    assert!(cases.len() >= 19, "{} cases", cases.len());
    for c in cases {
        let name = c["name"].as_str().ok_or("no name")?;
        let cap = c["capture"].as_str().ok_or("no capture")?;
        let pair = |(s, t): (InputState, String)| serde_json::json!([s.as_str(), t]);
        assert_eq!(pair(classify_input(cap)), c["classify"], "{name}: classify");
        assert_eq!(
            pair(classify_turn(cap)),
            c["classify_turn"],
            "{name}: classify_turn"
        );
        assert_eq!(cli(cap)?, c["cli"].as_str().ok_or("no cli")?, "{name}: cli");
    }
    Ok(())
}
