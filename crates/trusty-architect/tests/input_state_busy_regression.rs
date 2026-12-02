//! #12433: a pane showing a running turn reads `busy` in `tm architect input-state`.
//!
//! Why: the Architect's skills gate every send on this verb's second field
//! being `empty` or `suggestion`. On 48a5889047 the verb printed `empty` for a
//! pane under "✶ Thinking…", so a send landed in the running turn.
//! What: the verb over the golden's running-turn captures (recorded from the
//! Architect checkout's `input-state.py`) prints `busy`. Uses only the verb, so
//! it also runs against the pre-fix code.
//! Test: this file.

use std::fs;
use std::path::Path;

use serde_json::Value;
use trusty_architect::ScriptedTmux;
use trusty_architect::verbs::{self, InputTarget};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn a_running_turn_reads_busy_never_empty() -> TestResult {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/input_state/golden.json");
    let g: Value = serde_json::from_str(&fs::read_to_string(p)?)?;
    let cases = g["cases"].as_array().ok_or("no cases")?;
    for name in [
        "rel_busy_box",
        "turn_spinner",
        "turn_esc_to_interrupt",
        "busy_empty",
        "busy_suggestion",
        "esc_to_interrupt_footer",
    ] {
        let c = cases
            .iter()
            .find(|c| c["name"] == name)
            .ok_or(format!("no case {name}"))?;
        let cap = c["capture"].as_str().ok_or("no capture")?;
        let tmux = ScriptedTmux::new().script("capture-pane", cap);
        let out = verbs::input_state(&tmux, &[InputTarget::parse("=tm-fixture:")?]);
        assert!(out.error.is_none(), "{name}: {:?}", out.error);
        assert_eq!(
            out.stdout.split_whitespace().nth(1),
            Some("busy"),
            "{name}: {:?}",
            out.stdout
        );
    }
    Ok(())
}
