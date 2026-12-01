//! W1b: `doc_sync.py`'s comparison form and `share_links.content_hash` against goldens.
//!
//! What: every line in `tests/fixtures/share/normalise_cases.json` normalises
//! to the script's text, and every text yields the script's blocks and hash.

use std::fs;
use std::path::Path;

use serde_json::Value;
use trusty_architect::share::links::content_hash;
use trusty_architect::share::normalise::{blocks, normalise_line};

#[test]
fn share_normalise_matches_python_goldens() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/share/normalise_cases.json");
    let golden: Value =
        serde_json::from_str(&fs::read_to_string(p).expect("fixture")).expect("JSON");
    let lines = golden["lines"].as_array().expect("lines");
    assert!(lines.len() >= 60, "every golden line is present");
    let mut wrong = Vec::new();
    for pair in lines {
        let (line, want) = (
            pair[0].as_str().expect("line"),
            pair[1].as_str().expect("norm"),
        );
        let got = normalise_line(line);
        if got != want {
            wrong.push(format!("{line:?}: got {got:?}, want {want:?}"));
        }
    }
    assert!(
        wrong.is_empty(),
        "normalise_line mismatches:\n{}",
        wrong.join("\n")
    );
    for case in golden["texts"].as_array().expect("texts") {
        let text = case["text"].as_str().expect("text");
        let got: Vec<Value> = blocks(text)
            .into_iter()
            .map(|b| serde_json::json!([b.norm, b.raw, b.lineno]))
            .collect();
        assert_eq!(Value::Array(got), case["blocks"], "blocks of {text:?}");
        assert_eq!(
            content_hash(text),
            case["content_hash"].as_str().expect("hash"),
            "hash of {text:?}"
        );
    }
}
