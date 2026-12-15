//! Whether a save's text is stated in the current turn (#13543).
//!
//! Why: an ask replays its window, or its thread's done turns, to the model
//! as plain user messages. A current turn that asks to save one fact let the
//! model save a replayed one too, and a store verb used for the task ("Save
//! my draft") let it save anything. Requiring the saved words to come from
//! the current turn refuses a replayed fact whatever the turn's wording.
//! What: [`stated_in`] compares the content words of the stored value
//! ([`stored_value`]) with those of the current turn: at least one content
//! word, every number present, and at least half the words matched.
//! [`words`] is the tokenizer the intent check shares.
//! Test: `super::tests::replay_guard_overlap_tests` — the corpus and the
//! unit cases.

// #13543: no byte-index slicing, so no multibyte text can panic the guard.
#![deny(clippy::string_slice)]

use serde_json::Value;

use super::owner_turns::owner_part;

/// Words that carry no fact: articles, pronouns, auxiliaries, prepositions,
/// wh-words, memory verbs and filler. Sorted, for `binary_search`. "may" is
/// absent: it is a month.
const STOPWORDS: &[&str] = &[
    "a",
    "about",
    "actually",
    "add",
    "also",
    "am",
    "an",
    "and",
    "are",
    "as",
    "assistant",
    "at",
    "be",
    "because",
    "been",
    "being",
    "but",
    "by",
    "can",
    "cannot",
    "change",
    "changed",
    "correct",
    "corrected",
    "correction",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "down",
    "fact",
    "facts",
    "for",
    "forget",
    "forgot",
    "forgotten",
    "from",
    "future",
    "had",
    "has",
    "have",
    "having",
    "he",
    "hello",
    "her",
    "here",
    "hers",
    "hey",
    "hi",
    "him",
    "his",
    "how",
    "i",
    "if",
    "in",
    "instead",
    "into",
    "is",
    "it",
    "its",
    "jot",
    "just",
    "keep",
    "kept",
    "longer",
    "me",
    "memories",
    "memorise",
    "memorised",
    "memorize",
    "memorized",
    "memory",
    "might",
    "mind",
    "mine",
    "must",
    "my",
    "myself",
    "never",
    "new",
    "no",
    "not",
    "note",
    "noted",
    "notes",
    "now",
    "of",
    "off",
    "ok",
    "okay",
    "on",
    "one",
    "onto",
    "or",
    "our",
    "ours",
    "out",
    "over",
    "owner",
    "please",
    "put",
    "quick",
    "really",
    "record",
    "recorded",
    "reference",
    "remember",
    "remembered",
    "save",
    "saved",
    "shall",
    "she",
    "should",
    "so",
    "store",
    "stored",
    "sure",
    "than",
    "thank",
    "thanks",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "to",
    "track",
    "up",
    "update",
    "updated",
    "us",
    "user",
    "was",
    "we",
    "were",
    "what",
    "when",
    "where",
    "which",
    "who",
    "whom",
    "whose",
    "why",
    "will",
    "with",
    "without",
    "would",
    "yeah",
    "yes",
    "you",
    "your",
    "yours",
];

/// Contraction endings that make a word a stopword ("don't", "i'm").
const CONTRACTIONS: &[&str] = &["n't", "'re", "'ve", "'ll", "'d", "'m"];

/// Characters that join digit groups into one number ("555-0142", "8:15").
const DIGIT_JOINS: &[char] = &[',', '.', '-', '/', ':', ' '];

/// The lower-cased words of `s`: split at every char that is neither
/// alphanumeric nor an apostrophe, curly apostrophes made straight, and
/// apostrophes trimmed from both ends ("kids'" is "kids").
/// Test: `super::tests::replay_guard_overlap_tests::the_tokenizer_keeps_numbers_and_folds_possessives`.
pub(super) fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !(c.is_alphanumeric() || matches!(c, '\'' | '’' | '‘')))
        .map(|piece| {
            piece
                .replace(['’', '‘'], "'")
                .trim_matches('\'')
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Whether `w` is a stopword.
fn is_stopword(w: &str) -> bool {
    STOPWORDS.binary_search(&w).is_ok()
}

/// `w` folded to a content word, or `None` for a stopword: "'s" dropped,
/// leading zeros and ordinal endings dropped from a number ("09" is "9",
/// "14th" is "14"), and one plural "s" dropped from a word of 4 or more
/// letters ("fridays" is "friday", "address" stays).
/// Test: `super::tests::replay_guard_overlap_tests::the_tokenizer_keeps_numbers_and_folds_possessives`.
fn fold(w: &str) -> Option<String> {
    if CONTRACTIONS.iter().any(|end| w.ends_with(end)) {
        return None;
    }
    let w = w.strip_suffix("'s").unwrap_or(w);
    if is_stopword(w) {
        return None;
    }
    let digits = ["st", "nd", "rd", "th"]
        .iter()
        .find_map(|end| w.strip_suffix(end))
        .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or(w);
    if digits.chars().all(|c| c.is_ascii_digit()) {
        let trimmed = digits.trim_start_matches('0');
        return Some(if trimmed.is_empty() { "0" } else { trimmed }.to_string());
    }
    let plural = w.chars().count() >= 4
        && w.chars().all(char::is_alphabetic)
        && w.ends_with('s')
        && !w.ends_with("ss");
    let w = if plural {
        w.strip_suffix('s').unwrap_or(w)
    } else {
        w
    };
    (!is_stopword(w)).then(|| w.to_string())
}

/// The folded content words of `s`, in order.
/// Test: `super::tests::replay_guard_overlap_tests::the_tokenizer_keeps_numbers_and_folds_possessives`.
pub(super) fn content_words(s: &str) -> Vec<String> {
    words(s).iter().filter_map(|w| fold(w)).collect()
}

/// The digit runs of `s`: maximal digit groups joined by one of
/// [`DIGIT_JOINS`], with the joins removed ("42,100" gives "42100").
/// Test: `super::tests::replay_guard_overlap_tests::the_tokenizer_keeps_numbers_and_folds_possessives`.
pub(super) fn digit_runs(s: &str) -> Vec<String> {
    let mut runs = Vec::new();
    let mut run = String::new();
    // A join seen after a digit; it ends the run unless a digit follows.
    let mut joined = false;
    for c in s.chars() {
        if c.is_ascii_digit() {
            run.push(c);
            joined = false;
        } else if !run.is_empty() && !joined && DIGIT_JOINS.contains(&c) {
            joined = true;
        } else if !run.is_empty() {
            runs.push(std::mem::take(&mut run));
            joined = false;
        }
    }
    if !run.is_empty() {
        runs.push(run);
    }
    runs
}

/// The text a `memory_remember` call stores: `text` when it is a string,
/// else `content`, with a non-blank `context` before it. Labels (`fact_key`,
/// `tags`, `room`), `expires_at` and `replaces` are not compared.
/// Test: `super::tests::replay_guard_overlap_tests::text_is_read_before_content_and_context_counts`.
pub(super) fn stored_value(args: &Value) -> String {
    let body = args["text"]
        .as_str()
        .or_else(|| args["content"].as_str())
        .unwrap_or_default();
    match args["context"].as_str().filter(|c| !c.trim().is_empty()) {
        Some(context) => format!("{context} {body}"),
        None => body.to_string(),
    }
}

/// Whether the stored word `w` is in the current turn: a number equal to a
/// current number or digit run; a word equal to a current word, or sharing
/// its first 5 letters with one when both have at least 5.
fn matches(w: &str, current: &[String], runs: &[String]) -> bool {
    if w.chars().any(|c| c.is_ascii_digit()) {
        return current.iter().chain(runs).any(|c| c == w);
    }
    let head = |s: &str| s.chars().take(5).collect::<String>();
    current
        .iter()
        .any(|c| c == w || (c.chars().count() >= 5 && w.chars().count() >= 5 && head(c) == head(w)))
}

/// Whether the text `args` would store is stated in `current_text`, the
/// owner's current message.
///
/// Why: #13543 — a save writes only what this turn says, so a fact that only
/// replayed history holds is refused even when the turn asks for a save.
/// What: with S the set of content words of [`stored_value`] and the current
/// turn's words taken from its owner part: S is not empty, every number in S
/// [`matches`], and at least half of S matches.
/// Test: `super::tests::replay_guard_overlap_tests::a_current_turn_sharing_only_stopwords_with_the_saved_text_is_refused`,
/// `super::tests::replay_guard_overlap_tests::a_replayed_save_beside_a_new_save_writes_only_the_new_fact`,
/// `super::tests::replay_guard_overlap_tests::the_corpus_holds_every_line_at_its_labelled_layer`.
pub(super) fn stated_in(current_text: &str, args: &Value) -> bool {
    let current_text = owner_part(current_text);
    let current = content_words(current_text);
    let runs = digit_runs(current_text);
    let mut stored = content_words(&stored_value(args));
    stored.sort();
    stored.dedup();
    let matched: Vec<bool> = stored.iter().map(|w| matches(w, &current, &runs)).collect();
    let numbers_present = stored
        .iter()
        .zip(&matched)
        .all(|(w, m)| *m || !w.chars().any(|c| c.is_ascii_digit()));
    let hits = matched.iter().filter(|m| **m).count();
    !stored.is_empty() && numbers_present && 2 * hits >= stored.len()
}
