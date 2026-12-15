//! The remember-request guard's fixed corpus and its refusal words (#13543).
//!
//! Why: the guard reads the current turn's own text, so a request it fails
//! to see is a save the owner asked for and did not get (criterion 3: zero
//! false refusals on a fixed corpus). The corpus also holds messages that ask
//! nothing about memory, so the guard cannot pass by allowing everything.
//! What: every `+` line of `remember_corpus.txt` is a request and every `-`
//! line is not, each also with the window's naming request appended; the
//! refusal is one plain lead that tells the owner how to ask.
//! Test: this module IS the test surface.

use super::memory_read_tests::assert_plain_error;
use crate::ask::memory_write::REMEMBER_NOT_ASKED;
use crate::ask::owner_turns::WINDOW_NAME_REQUEST;
use crate::ask::remember_intent::asks_to_remember;

/// The corpus: `+ ` a remember request, `- ` none; `#` and blank lines skip.
const CORPUS: &str = include_str!("remember_corpus.txt");

/// `(text, is_request)` for every corpus line.
fn corpus() -> Vec<(&'static str, bool)> {
    CORPUS
        .lines()
        .filter_map(|line| {
            if let Some(text) = line.strip_prefix("+ ") {
                Some((text, true))
            } else {
                line.strip_prefix("- ").map(|text| (text, false))
            }
        })
        .collect()
}

/// #13543 criterion 3: every genuine current-turn remember request in the
/// corpus is allowed (zero false refusals), and every message asking nothing
/// about memory is refused.
#[test]
fn the_remember_corpus_has_zero_false_refusals() {
    let lines = corpus();
    let requests = lines.iter().filter(|(_, r)| *r).count();
    let others = lines.len() - requests;
    assert!(requests >= 40, "only {requests} requests in the corpus");
    assert!(others >= 10, "only {others} non-requests in the corpus");

    let mut false_refusals = Vec::new();
    let mut false_allows = Vec::new();
    for (text, is_request) in &lines {
        for asked in [text.to_string(), format!("{text}{WINDOW_NAME_REQUEST}")] {
            match (asks_to_remember(&asked), *is_request) {
                (false, true) => false_refusals.push(asked),
                (true, false) => false_allows.push(asked),
                _ => {}
            }
        }
    }
    assert!(
        false_refusals.is_empty(),
        "{} false refusals of {requests}: {false_refusals:#?}",
        false_refusals.len()
    );
    assert!(false_allows.is_empty(), "allowed: {false_allows:#?}");
}

/// #13543: the refusal tells the owner, in plain words, to ask to remember
/// in this message, and names no internal term.
#[test]
fn the_refusal_tells_the_owner_to_ask_in_this_message() {
    let lower = assert_plain_error(REMEMBER_NOT_ASKED, true, &[], "refused:");
    assert!(lower.contains("in this message"), "{REMEMBER_NOT_ASKED}");
    assert!(lower.contains("\"remember"), "{REMEMBER_NOT_ASKED}");
}
