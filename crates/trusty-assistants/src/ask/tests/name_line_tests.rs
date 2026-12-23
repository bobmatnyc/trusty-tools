//! The Rust thread-name rule against the shared name-line cases (#13197).
//!
//! Why: the chat server (`prototype/chat/thread_names.py`) and the Rust rule
//! must agree on which line names a thread and what the name is; one case
//! file holds the agreed behaviour.
//! What: every case of `tests/fixtures/name_lines.json`, read at test time as
//! `prototype/chat/test_name_lines.py` reads it, runs through
//! [`split_name`]; each must give the case's `text` and `name`.
//! Test: this module IS the test surface.

use std::collections::HashSet;
use std::path::Path;

use serde_json::Value;

use crate::ask::writing::split_name;

/// The shared case file, relative to the crate root.
const CASES: &str = "tests/fixtures/name_lines.json";

/// Every case of the shared file, read from disk.
fn cases() -> Vec<Value> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(CASES);
    let raw = std::fs::read_to_string(&path).expect("shared name-line cases readable");
    let doc: Value = serde_json::from_str(&raw).expect("shared name-line cases are JSON");
    doc["cases"].as_array().expect("a `cases` array").clone()
}

/// Why: #13197 — the Rust rule matched 26 of the 29 cases: it trimmed the
/// trailing newline of a nameless answer (`fenced-name-last-unclosed`,
/// `no-name-byte-for-byte`) and took an empty `thread-name:` line as a name
/// (`empty-name`); it also returned the raw line, not the cleaned name.
#[test]
fn the_rust_rule_matches_every_shared_case() {
    let cases = cases();
    assert!(cases.len() >= 29, "{} cases", cases.len());
    let ids: HashSet<&str> = cases.iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(ids.len(), cases.len(), "case ids are unique");
    let mut failed = Vec::new();
    for case in &cases {
        let id = case["id"].as_str().expect("id");
        let input = case["input"].as_str().expect("input");
        let want = (
            case["text"].as_str().expect("text"),
            case["name"].as_str().map(str::to_string),
        );
        let got = split_name(input);
        if got != want {
            failed.push(format!("{id}: got {got:?}, want {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
