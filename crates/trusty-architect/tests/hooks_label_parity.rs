//! #12291: the hook's technical-level line matches the bundled Python.
//!
//! Why: the port's label came from the Architect checkout (`TECHNICAL LEVEL`)
//! while the bundled `python/trusty-architect/scripts`, the truth (#12433),
//! prints `TECH LEVEL`; the hook goldens shared the checkout's label, so no
//! test saw the drift.
//! What: `fixtures/hooks/gen_level_bundled.py` records the bundled
//! `technical_level.line()` per level into `golden_level_bundled.json`; each
//! recorded line must equal the port's [`line`], and the golden must name the
//! bundled commit it came from.
//! Test: `hook_level_label_matches_the_bundled_python`.

mod golden_source;

use std::path::Path;

use golden_source::bundled_source_problems;
use serde_json::Value;
use trusty_architect::technical_level::line;

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hooks/golden_level_bundled.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// Why: AC1 of #12291: the Rust hook prints the bundled Python's level line, label included.
/// What: every `line` case of `golden_level_bundled.json` against [`line`], plus its provenance.
/// Test: this test.
#[test]
fn hook_level_label_matches_the_bundled_python() {
    let g = golden();
    assert_eq!(bundled_source_problems(&g), Vec::<String>::new());
    assert!(
        g["bundled_source"]["scripts"]
            .get("technical_level.py")
            .is_some(),
        "technical_level.py has no bundled source"
    );
    let cases = g["line"].as_array().expect("cases");
    assert!(cases.len() >= 6, "{} cases", cases.len());
    let bad: Vec<String> = cases
        .iter()
        .filter_map(|c| {
            let level = c["level"].as_str().expect("level");
            let want = c["line"].as_str().expect("line");
            let got = line(level);
            (got != want).then(|| format!("{level:?}: got {got:?}\n   want {want:?}"))
        })
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
