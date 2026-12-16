//! Whether a `memory_remember` call may run in the current turn (#13543).
//!
//! Why: an ask replays its window, or its thread's done turns, to the model as
//! plain user messages, so a past "remember X" reached the model as if asked
//! again and `memory_remember` wrote a drawer the owner did not ask for in
//! this turn. The engine knows which text is the current turn's own, so a
//! save runs only when that text asks for one and states what is saved.
//! What: [`remember_allowed`] refuses, in order, a turn with no current text,
//! a current text that [`asks_to_remember`] reads as no request, a turn whose
//! memory reads were not recorded, and a saved text not stated in the current
//! turn or holding a word only the replayed history, or a memory read earlier
//! in the turn ([`memory_reads`]) that the save's drawer does not lend, holds
//! ([`super::remember_overlap`]).
//! [`asks_to_remember`] is a light word check: the overlap layer refuses what
//! it lets through by mistake.
//! Test: `super::tests::replay_guard_intent_tests` — the corpus —,
//! `super::tests::replay_guard_overlap_tests` and
//! `super::tests::replay_guard_tests` through the engine.

// #13543: no byte-index slicing, so no multibyte text can panic the guard.
#![deny(clippy::string_slice)]

use serde_json::Value;
use trusty_code::mcp::composed_name;

use super::live_state::ToolCalls;
use super::memory_read::{MEMORY_READ_TOOLS, MEMORY_SERVER};
use super::memory_write::MEMORY_LIST_TOOL_NAME;
use super::owner_turns::{AskTurn, owner_part};
use super::remember_overlap::{stated_in, words};

/// Words dropped from a sentence's start: greetings, connectors and filler.
const FILLERS: &[&str] = &[
    "hi", "hey", "hello", "ok", "okay", "thanks", "thank", "also", "and", "so", "oh", "btw",
    "quick", "one", "actually", "alright", "right", "well", "great", "cool", "sure", "yes", "yeah",
    "please",
];

/// First words that open a question.
const QUESTION_WORDS: &[&str] = &[
    "what", "which", "who", "whom", "whose", "when", "where", "why", "how", "is", "are", "was",
    "were", "what's", "who's", "where's", "when's", "how's", "why's",
];

/// Words that, right after a recall verb, make it an instruction or a
/// recall: "remember to mention", "remember when", "remember what I said".
const CLAUSE_WORDS: &[&str] = &[
    "to", "when", "what", "how", "where", "if", "whether", "why", "who", "which",
];

/// Subjects that, right before a recall verb, make it a statement or a
/// recall: "I can't ... I remember", "what you remember".
const SUBJECTS: &[&str] = &["i", "you", "we", "they", "he", "she"];

/// Store verbs that ask for a save when they open the sentence.
const STORE_VERBS: &[&str] = &[
    "save",
    "store",
    "note",
    "jot",
    "record",
    "update",
    "change",
    "correct",
    "correction",
];

/// Characters that end a sentence: ASCII, the ellipsis, and full-width forms.
const SENTENCE_ENDS: &[char] = &['.', '!', '?', ';', '\n', '…', '？', '！', '。', '；'];

/// Detail of a refusal: the turn carries no current text.
pub(super) const NO_CURRENT_TEXT: &str = "refused: the turn carries no current text";
/// Detail of a refusal: the current turn asks for no save.
pub(super) const NO_SAVE_ASKED: &str = "refused: the current turn asks for no save";
/// Detail of a refusal: the saved text is not in the current turn.
pub(super) const NOT_IN_TURN: &str = "refused: the saved text is not in the current turn";
/// Detail of a refusal: the turn's memory reads were not recorded (#13543).
pub(super) const NO_TURN_READS: &str = "refused: the turn's memory reads were not recorded";

/// Whether `word` negates the verb after it: "not", "never", "cannot", or an
/// "n't" form ("can't", "don't", "won't").
fn is_negation(word: &str) -> bool {
    matches!(word, "not" | "never" | "cannot") || word.ends_with("n't")
}

/// The word at `i` of `t`, or "" past either end.
fn at(t: &[String], i: usize) -> &str {
    t.get(i).map_or("", String::as_str)
}

/// `t` without its leading greetings, connectors and polite openings:
/// [`FILLERS`], "you" after "thank", and "can|could|would|will you".
/// Test: `super::tests::replay_guard_overlap_tests::a_greeting_or_connector_before_a_polite_opening_is_not_a_subject`.
fn drop_prefix(t: &[String]) -> &[String] {
    let mut i = 0;
    loop {
        let (word, next) = (at(t, i), at(t, i + 1));
        if word == "thank" && next == "you" {
            i += 2;
        } else if FILLERS.contains(&word) {
            i += 1;
        } else if matches!(word, "can" | "could" | "would" | "will") && next == "you" {
            i += 2;
        } else {
            break;
        }
    }
    t.get(i..).unwrap_or_default()
}

/// Whether `t` opens as a question: a wh-word or "is|are|was|were" first, or
/// "do|does|did" before a subject ("do not forget" is no question).
fn is_question(t: &[String]) -> bool {
    let (first, second) = (at(t, 0), at(t, 1));
    QUESTION_WORDS.contains(&first)
        || (matches!(first, "do" | "does" | "did")
            && matches!(second, "you" | "i" | "we" | "they" | "he" | "she" | "it"))
}

/// Whether the word at `i` of `t` asks for a save.
///
/// What: the cue rules; `remember|memorize|memorise` and `forget` count
/// unless a subject stands before or a clause word after; the first three
/// also not after a negation within two words ("don't forget" asks). A store
/// verb counts first in the sentence, "note" also after "a". "memory",
/// "keep ... mind|track", "for|future reference", "is|are|'s now" and "no
/// longer" count unless a negation stands earlier in the sentence.
/// Test: `super::tests::replay_guard_intent_tests::the_remember_corpus_has_zero_false_refusals`.
fn cue(t: &[String], i: usize) -> bool {
    let (word, prev) = (at(t, i), if i == 0 { "" } else { at(t, i - 1) });
    let recall = matches!(word, "remember" | "memorize" | "memorise");
    if recall || word == "forget" {
        let negated = t
            .get(i.saturating_sub(2)..i)
            .unwrap_or_default()
            .iter()
            .any(|w| is_negation(w));
        return !SUBJECTS.contains(&prev)
            && !CLAUSE_WORDS.contains(&at(t, i + 1))
            && !(recall && negated);
    }
    if STORE_VERBS.contains(&word) && (i == 0 || (word == "note" && prev == "a")) {
        return true;
    }
    let phrase = match word {
        "memory" => true,
        "keep" => (1..=4).any(|k| at(t, i + k) == "mind") || at(t, i + 1) == "track",
        "reference" => matches!(prev, "for" | "future"),
        "now" => matches!(prev, "is" | "are") || prev.ends_with("'s"),
        "longer" => prev == "no",
        _ => false,
    };
    phrase
        && !t
            .get(..i)
            .unwrap_or_default()
            .iter()
            .any(|w| is_negation(w))
}

/// Whether `text`, the owner's current message, asks to save, correct or
/// forget a fact.
///
/// Why: #13543 — the guard on `memory_remember` must never refuse a request
/// the owner made in this turn (criterion 3). It need not refuse every other
/// use of a memory word: the overlap layer refuses a save of words the turn
/// does not state.
/// What: true when a sentence of `text` without the window's naming request,
/// split at [`SENTENCE_ENDS`], into [`words`], with its leading
/// filler and polite opening dropped ([`drop_prefix`]), does not open as a
/// question ([`is_question`]) and holds a [`cue`].
/// Test: `super::tests::replay_guard_intent_tests::the_remember_corpus_has_zero_false_refusals`,
/// `super::tests::replay_guard_overlap_tests::multibyte_punctuation_around_the_verb_and_in_the_content_never_panics`.
pub(crate) fn asks_to_remember(text: &str) -> bool {
    owner_part(text)
        // #13543: also at the ellipsis and the full-width terminators.
        .split(SENTENCE_ENDS)
        .any(|sentence| {
            let all = words(sentence);
            let t = drop_prefix(&all);
            !t.is_empty() && !is_question(t) && (0..t.len()).any(|i| cue(t, i))
        })
}

/// The text every trusty-memory read and own `memory_list` returned earlier
/// in the turn `calls` records, one result per line; `None` when `calls` is
/// not recorded ([`ToolCalls::is_logged`]), so the caller refuses.
///
/// Why: #13543 — a memory read's result reaches the model as a tool message,
/// so a fact it returns is history, not the owner's words this turn.
/// What: the `text` of each record, failed ones too, whose name is
/// [`MEMORY_LIST_TOOL_NAME`] or a [`MEMORY_READ_TOOLS`] read composed with
/// [`MEMORY_SERVER`]. Any other tool's result is the turn's own material.
/// Test: `super::tests::replay_guard_tests::a_plain_ask_refuses_a_save_of_a_word_only_its_memory_list_result_holds`,
/// `super::tests::replay_guard_tests::a_plain_ask_refuses_a_save_of_a_word_only_its_memory_recall_result_holds`,
/// `super::tests::replay_guard_tests::a_remember_on_a_registry_whose_calls_are_not_recorded_is_refused`.
pub(crate) fn memory_reads(calls: &ToolCalls) -> Option<String> {
    if !calls.is_logged() {
        return None;
    }
    let is_read = |name: &str| {
        name == MEMORY_LIST_TOOL_NAME
            || MEMORY_READ_TOOLS
                .iter()
                .any(|tool| composed_name(MEMORY_SERVER, tool) == name)
    };
    let mut text = String::new();
    for record in calls.snapshot().iter().filter(|r| is_read(r.name.as_str())) {
        text.push_str(&record.text);
        text.push('\n');
    }
    Some(text)
}

/// Whether `turn` may run a `memory_remember` call with `args`, given
/// `reads`, the turn's earlier memory reads ([`memory_reads`]); the `Err` is
/// the refusal detail to log.
///
/// Why: #13543 — replayed history is no request; only this turn's own text
/// is, and a save writes only what that text states.
/// What: refused when the turn carries no current text (fail closed), when
/// [`asks_to_remember`] reads none, when `reads` is `None` (fail closed), or
/// when [`stated_in`] does not hold over the turn's replayed history and
/// `reads`, compared apart.
/// Test: `super::tests::replay_guard_overlap_tests::a_turn_with_no_current_text_refuses_every_save`,
/// `super::tests::replay_guard_overlap_tests::the_corpus_holds_every_line_at_its_labelled_layer`,
/// `super::tests::replay_guard_tests::a_turn_with_no_current_text_cannot_remember`,
/// `super::tests::replay_guard_tests::a_remember_on_a_registry_whose_calls_are_not_recorded_is_refused`,
/// `super::tests::replay_guard_tests::a_save_reusing_a_listed_drawer_s_wording_for_a_stated_value_writes`.
pub(crate) fn remember_allowed(
    turn: &AskTurn,
    reads: Option<&str>,
    args: &Value,
) -> Result<(), &'static str> {
    let current = turn.current_text().ok_or(NO_CURRENT_TEXT)?;
    if !asks_to_remember(current) {
        return Err(NO_SAVE_ASKED);
    }
    // #13543: an in-turn memory read is history too; unrecorded, refuse.
    let reads = reads.ok_or(NO_TURN_READS)?;
    // #13543: reads apart from the window, so a replaced drawer or a label lends its wording.
    if !stated_in(current, turn.replayed_text(), reads, args) {
        return Err(NOT_IN_TURN);
    }
    Ok(())
}
