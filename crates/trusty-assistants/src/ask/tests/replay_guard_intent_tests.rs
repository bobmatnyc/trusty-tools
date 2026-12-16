//! The remember guard's fixed corpus, read by the intent layer (#13543).
//!
//! Why: the guard reads the current turn's own text, so a request it fails
//! to see is a save the owner asked for and did not get (criterion 3: zero
//! false refusals on a fixed corpus). The corpus also holds messages that ask
//! nothing about memory, so the guard cannot pass by allowing everything.
//! What: every `+`, `~`, `^`, `*` and `!` line of `remember_corpus.txt`
//! passes the intent check and every `-` line does not, each also with the window's naming
//! request appended; the refusal is one plain lead that tells the owner how
//! to ask. The overlap layer's reading is `replay_guard_overlap_tests`.
//! Test: this module IS the test surface.

use super::memory_read_tests::assert_plain_error;
use crate::ask::memory_write::REMEMBER_NOT_ASKED;
use crate::ask::owner_turns::WINDOW_NAME_REQUEST;
use crate::ask::remember_intent::asks_to_remember;

/// The corpus; `#` and blank lines skip.
const CORPUS: &str = include_str!("remember_corpus.txt");

/// The layer a corpus line names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Label {
    /// `+`: both layers pass; the value is the text the guard allows.
    Save(&'static str),
    /// `-`: the intent check refuses.
    Intent,
    /// `~`: the intent check allows and the overlap check refuses.
    Overlap,
    /// `^`: the intent check allows and, over the replayed history, the
    /// window-word rule refuses (#13543).
    Window,
    /// `*` and `!`, as `(value, reads, saves)`: a memory read earlier in the
    /// turn returned each drawer of `reads` (split at `" || "`); the guard
    /// allows `value` when `saves`, and otherwise refuses it, saving it with
    /// no read (#13543).
    Read(&'static str, &'static str, bool),
}

/// The [`Label::Read`] of a `*` (`saves`) or `!` line's `rest`.
fn read_label(rest: &'static str, saves: bool) -> (&'static str, Label) {
    let (turn, tail) = rest.split_once(" => ").expect("a read line names a value");
    let (value, reads) = tail.split_once(" || ").expect("a read line names a read");
    (turn, Label::Read(value, reads, saves))
}

/// `(turn, label)` for every corpus line.
pub(super) fn corpus() -> Vec<(&'static str, Label)> {
    CORPUS
        .lines()
        .filter_map(|line| {
            if let Some(rest) = line.strip_prefix("+ ") {
                let (turn, value) = rest.split_once(" => ").expect("a `+` line names a value");
                Some((turn, Label::Save(value)))
            } else if let Some(turn) = line.strip_prefix("- ") {
                Some((turn, Label::Intent))
            } else if let Some(turn) = line.strip_prefix("^ ") {
                Some((turn, Label::Window))
            } else if let Some(rest) = line.strip_prefix("* ") {
                Some(read_label(rest, true))
            } else if let Some(rest) = line.strip_prefix("! ") {
                Some(read_label(rest, false))
            } else {
                line.strip_prefix("~ ").map(|turn| (turn, Label::Overlap))
            }
        })
        .collect()
}

/// The turn as written and with the window's naming request appended.
pub(super) fn both_forms(turn: &str) -> [String; 2] {
    [turn.to_string(), format!("{turn}{WINDOW_NAME_REQUEST}")]
}

/// #13543 criterion 3: every `+`, `~`, `^`, `*` and `!` line passes the intent check (zero
/// false refusals), and every `-` line, asking nothing about memory, fails it.
#[test]
fn the_remember_corpus_has_zero_false_refusals() {
    let lines = corpus();
    let count = |want: fn(&Label) -> bool| lines.iter().filter(|(_, l)| want(l)).count();
    let saves = count(|l| matches!(l, Label::Save(_)));
    let intent = count(|l| *l == Label::Intent);
    let overlap = count(|l| matches!(l, Label::Overlap | Label::Window));
    assert!(saves >= 50, "only {saves} `+` lines in the corpus");
    assert!(intent >= 25, "only {intent} `-` lines in the corpus");
    assert!(overlap >= 20, "only {overlap} `~` lines in the corpus");

    let mut false_refusals = Vec::new();
    let mut false_allows = Vec::new();
    for (turn, label) in &lines {
        let asks = *label != Label::Intent;
        for asked in both_forms(turn) {
            match (asks_to_remember(&asked), asks) {
                (false, true) => false_refusals.push(asked),
                (true, false) => false_allows.push(asked),
                _ => {}
            }
        }
    }
    assert!(
        false_refusals.is_empty(),
        "{} false refusals of {}: {false_refusals:#?}",
        false_refusals.len(),
        saves + overlap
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
