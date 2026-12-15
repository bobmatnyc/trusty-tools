//! Whether the owner's current message asks to change memory (#13543).
//!
//! Why: an ask replays its window, or its thread's done turns, to the model as
//! plain user messages, so a past "remember X" reached the model as if asked
//! again and `memory_remember` wrote a drawer the owner did not ask for in
//! this turn. The engine knows which text is the current turn's own, so a
//! save runs only when that text asks for one.
//! What: [`asks_to_remember`] reads the current turn's text, without the
//! window's naming request, sentence by sentence: a sentence opening "can,
//! could, would or will you (please)" and a store verb ([`ASK_TO_STORE`]) is
//! a request, and so is a sentence that does not open as a question
//! ([`QUESTION_OPENING`]) and holds a memory verb ([`MEMORY_VERB`]):
//! remember, save, store, note, forget, a correction, and the like.
//! [`current_turn_asks_to_remember`] fails closed on a turn with no current
//! text.
//! Test: `super::tests::replay_guard_intent_tests` — the corpus — and
//! `super::tests::replay_guard_tests` through the engine.

use std::sync::LazyLock;

use regex::Regex;

use super::owner_turns::{AskTurn, owner_part};

/// "Can|could|would|will you (please) <store verb>" opening a sentence.
static ASK_TO_STORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:can|could|would|will)\s+you\s+(?:please\s+)?",
        r"(?:remember|keep|save|note|store|record|memori[sz]e|jot|not\s+forget|update|forget)\b",
    ))
    .expect("static regex")
});

/// A sentence opening as a question: a wh-word, "is|are|was|were", or
/// "do|does|did" before a subject ("do not forget" is no question).
static QUESTION_OPENING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:what|which|who|whom|whose|when|where|why|how|is|are|was|were)\b",
        r"|^(?:do|does|did)\s+(?:you|i|we|they|he|she|it)\b",
    ))
    .expect("static regex")
});

/// A verb or phrase asking to save, correct or forget a fact.
static MEMORY_VERB: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:remember|memori[sz]e|save|store|note|jot|record|forget|correction)\b",
        r"|\bkeep\s+(?:\w+\s+){0,2}in\s+mind\b|\bkeep\s+(?:track|a\s+note|a\s+record)\b",
        r"|\bmake\s+a\s+note\b|\bfor\s+(?:future\s+)?reference\b",
        r"|\b(?:in|into|to)\s+(?:your\s+)?memory\b",
        r"|\b(?:update|change|correct)\s+(?:my|it|that|this|the|your)\b",
        r"|\bis\s+now\b|\bno\s+longer\b",
    ))
    .expect("static regex")
});

/// Whether `text`, the owner's current message, asks to save, correct or
/// forget a fact.
///
/// Why: #13543 — the guard on `memory_remember` must never refuse a request
/// the owner made in this turn (criterion 3), and must refuse one that only
/// replayed history holds.
/// What: true when any sentence of `text` without the window's naming
/// request, split at `.`, `!`, `?` and newlines, opens with
/// [`ASK_TO_STORE`], or does not open as a question ([`QUESTION_OPENING`])
/// and holds a [`MEMORY_VERB`]. An empty message is no request.
/// Test: `super::tests::replay_guard_intent_tests::the_remember_corpus_has_zero_false_refusals`.
pub(crate) fn asks_to_remember(text: &str) -> bool {
    owner_part(text)
        .split(['.', '!', '?', '\n'])
        .map(str::trim)
        .any(|s| {
            ASK_TO_STORE.is_match(s) || (!QUESTION_OPENING.is_match(s) && MEMORY_VERB.is_match(s))
        })
}

/// Whether `turn`'s own current text asks to remember; `false` when the turn
/// carries none, so a turn kind that never sets it cannot write (#13543).
/// Test: `super::tests::replay_guard_tests::a_turn_with_no_current_text_cannot_remember`.
pub(crate) fn current_turn_asks_to_remember(turn: &AskTurn) -> bool {
    // #13543: fail closed — no current text is no request.
    turn.current_text().is_some_and(asks_to_remember)
}
