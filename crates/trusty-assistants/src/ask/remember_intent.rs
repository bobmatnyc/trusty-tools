//! Whether the owner's current message asks to change memory (#13543).
//!
//! Why: an ask replays its window, or its thread's done turns, to the model as
//! plain user messages, so a past "remember X" reached the model as if asked
//! again and `memory_remember` wrote a drawer the owner did not ask for in
//! this turn. The engine knows which text is the current turn's own, so a
//! save runs only when that text asks for one.
//! What: [`asks_to_remember`] reads the current turn's text, without the
//! window's naming request, sentence by sentence. A sentence opening as a
//! question asks nothing; any other sentence, with a leading "(can|could|
//! would|will you) (please)" dropped, is a request when one rule of the
//! table in [`clause_asks`] holds. [`current_turn_asks_to_remember`] fails
//! closed on a turn with no current text.
//! Test: `super::tests::replay_guard_intent_tests` — the corpus — and
//! `super::tests::replay_guard_tests` through the engine.

use std::sync::LazyLock;

use regex::{Match, Regex};

use super::owner_turns::{AskTurn, owner_part};

/// A sentence opening as a question: a wh-word, "is|are|was|were", or
/// "do|does|did" before a subject ("do not forget" is no question).
static QUESTION_OPENING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:what|which|who|whom|whose|when|where|why|how|is|are|was|were)\b",
        r"|^(?:do|does|did)\s+(?:you|i|we|they|he|she|it)\b",
    ))
    .expect("static regex")
});

/// "Can|could|would|will you", then "please", opening a sentence: dropped,
/// so "Can you note that ..." reads as the imperative "note that ...".
// #13543: one prefix for the polite and the plain imperative.
static POLITE_OPENING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:(?:can|could|would|will)\s+you\s+)?(?:please\s+)?").expect("static regex")
});

/// "remember", "memorise|memorize" or "forget", read with the words around
/// it by [`recall_verb_asks`].
static RECALL_VERB: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(?:remember|memori[sz]e|forget)\b").expect("static regex"));

/// "save|store|note|record|jot" opening the clause, then an object marker:
/// "that", "this", "it", "down", "my", "the fact" or a colon.
// #13543: these words are also nouns ("Store hours", "the note") and other
// senses ("save me time", "Save the draft", "Record the meeting").
static STORE_IMPERATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:save|store|note|record|jot)(?:\s+(?:it\s+)?down)?",
        r"(?:\s*:|\s+(?:that|this|it|down|my|the\s+fact)\b)",
    ))
    .expect("static regex")
});

/// A phrase that asks to keep or change a fact wherever it stands: "keep
/// (that) in mind", "keep track", "make a note", "for (future) reference",
/// "in|into|to (your) memory", "update|change|correct my|it|...", "is now",
/// "no longer", or "Correction: my ...".
static MEMORY_PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\bkeep\s+(?:\w+\s+){0,2}in\s+mind\b|\bkeep\s+(?:track|a\s+note|a\s+record)\b",
        r"|\bmake\s+a\s+note\b|\bfor\s+(?:future\s+)?reference\b",
        r"|\b(?:in|into|to)\s+(?:your\s+)?memory\b",
        r"|\b(?:update|change|correct)\s+(?:my|it|that|this|the|your)\b",
        r"|\bis\s+now\b|\bno\s+longer\b",
        // #13543: a correction of the owner's own fact, not of the task's input.
        r"|^correction\s*:\s*my\b",
    ))
    .expect("static regex")
});

/// Words that, right after a recall verb, make it an instruction or a
/// recall: "remember to mention", "remember when", "remember what I said".
const CLAUSE_WORDS: &[&str] = &[
    "to", "when", "what", "how", "where", "if", "whether", "why", "who", "which",
];

/// Subjects that, right before a recall verb, make it a statement or a
/// recall: "I can't ... I remember", "what you remember".
const SUBJECTS: &[&str] = &["i", "you", "we", "they", "he", "she"];

/// Whether `word`, lower-cased, negates the verb after it: "not", "never",
/// "cannot", or an "n't" form ("can't", "don't", "won't").
fn is_negation(word: &str) -> bool {
    matches!(word, "not" | "never" | "cannot") || word.ends_with("n't")
}

/// The word before (`before`) or after `m` in `s`, lower-cased, with the
/// curly apostrophe made straight; punctuation between is skipped.
fn word_beside(s: &str, m: &Match<'_>, before: bool) -> String {
    let is_word = |c: char| c.is_alphanumeric() || c == '\'' || c == '’';
    let word: String = if before {
        let head = s[..m.start()].trim_end_matches(|c: char| !is_word(c));
        let start = head.rfind(|c: char| !is_word(c)).map_or(0, |i| i + 1);
        head[start..].to_string()
    } else {
        let tail = s[m.end()..].trim_start_matches(|c: char| !is_word(c));
        tail.split(|c: char| !is_word(c))
            .next()
            .unwrap_or("")
            .to_string()
    };
    word.to_lowercase().replace('’', "'")
}

/// Whether one recall verb in `s` asks to keep or forget a fact.
///
/// Why: #13543 — "remember" also recalls ("Remember when ...", "what you
/// remember"), instructs ("Remember to mention ..."), or is negated ("I
/// can't remember", "Don't remember that").
/// What: false when the word before is a subject ([`SUBJECTS`]) or the word
/// after opens a clause ([`CLAUSE_WORDS`]); for remember and memorise, also
/// false after a negation ([`is_negation`]). "Don't forget X" stays a request.
/// Test: `super::tests::replay_guard_intent_tests::the_remember_corpus_has_zero_false_refusals`.
fn recall_verb_asks(s: &str, m: &Match<'_>) -> bool {
    let (prev, next) = (word_beside(s, m, true), word_beside(s, m, false));
    let forget = m.as_str().eq_ignore_ascii_case("forget");
    !SUBJECTS.contains(&prev.as_str())
        && !CLAUSE_WORDS.contains(&next.as_str())
        && (forget || !is_negation(&prev))
}

/// Whether `clause`, a sentence with its polite opening dropped, asks to
/// save, correct or forget a fact.
///
/// What: the rule table; any one holding makes a request:
/// - a recall verb ([`RECALL_VERB`]) that [`recall_verb_asks`] accepts;
/// - a store verb opening the clause with an object ([`STORE_IMPERATIVE`]);
/// - a keep, change or correction phrase ([`MEMORY_PHRASE`]).
///
/// Test: `super::tests::replay_guard_intent_tests::the_remember_corpus_has_zero_false_refusals`.
fn clause_asks(clause: &str) -> bool {
    RECALL_VERB
        .find_iter(clause)
        .any(|m| recall_verb_asks(clause, &m))
        || STORE_IMPERATIVE.is_match(clause)
        || MEMORY_PHRASE.is_match(clause)
}

/// Whether `text`, the owner's current message, asks to save, correct or
/// forget a fact.
///
/// Why: #13543 — the guard on `memory_remember` must never refuse a request
/// the owner made in this turn (criterion 3), and must refuse one that only
/// replayed history holds, or that a memory word used in another sense
/// suggests (criterion 1).
/// What: true when any sentence of `text` without the window's naming
/// request, split at `.`, `!`, `?` and newlines, does not open as a question
/// ([`QUESTION_OPENING`]) and, with its polite opening ([`POLITE_OPENING`])
/// dropped, passes [`clause_asks`]. An empty message is no request.
/// Test: `super::tests::replay_guard_intent_tests::the_remember_corpus_has_zero_false_refusals`.
pub(crate) fn asks_to_remember(text: &str) -> bool {
    owner_part(text)
        .split(['.', '!', '?', '\n'])
        .map(str::trim)
        .filter(|s| !QUESTION_OPENING.is_match(s))
        .any(|s| clause_asks(&POLITE_OPENING.replace(s, "")))
}

/// Whether `turn`'s own current text asks to remember; `false` when the turn
/// carries none, so a turn kind that never sets it cannot write (#13543).
/// Test: `super::tests::replay_guard_tests::a_turn_with_no_current_text_cannot_remember`.
pub(crate) fn current_turn_asks_to_remember(turn: &AskTurn) -> bool {
    // #13543: fail closed — no current text is no request.
    turn.current_text().is_some_and(asks_to_remember)
}
