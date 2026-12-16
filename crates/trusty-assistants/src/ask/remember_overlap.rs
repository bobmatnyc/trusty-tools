//! Whether a save's text is stated in the current turn (#13543).
//!
//! Why: an ask replays its window, or its thread's done turns, to the model
//! as plain user messages. A current turn that asks to save one fact let the
//! model save a replayed one too, and a store verb used for the task ("Save
//! my draft") let it save anything. Requiring the saved words to come from
//! the current turn refuses a replayed fact whatever the turn's wording.
//! What: [`stated_in`] compares the content words of each stored part
//! ([`stored_parts`]) with those of the current turn: at least one content
//! word, every number present, at least half the words matched, no word
//! that only the replayed history holds, and no word that only an in-turn
//! memory read holds unless the save corrects the drawer holding it
//! ([`Said::corrected_by`]). [`words`] is the tokenizer the intent check
//! shares.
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

/// The texts a `memory_remember` call stores, each compared on its own:
/// `text` when it is a string, else `content` ("" when neither is), then a
/// non-blank `context`. Labels (`fact_key`, `tags`, `room`), `expires_at` and
/// `replaces` are not compared.
/// Test: `super::tests::replay_guard_overlap_tests::text_is_read_before_content_and_context_counts`.
pub(super) fn stored_parts(args: &Value) -> Vec<&str> {
    let body = args["text"]
        .as_str()
        .or_else(|| args["content"].as_str())
        .unwrap_or_default();
    let context = args["context"].as_str().filter(|c| !c.trim().is_empty());
    std::iter::once(body).chain(context).collect()
}

/// The content words and digit runs of one text.
struct Said {
    words: Vec<String>,
    runs: Vec<String>,
}

impl Said {
    /// The content words and digit runs of `text`.
    fn of(text: &str) -> Self {
        Self {
            words: content_words(text),
            runs: digit_runs(text),
        }
    }

    /// Whether the stored word `w` is in this text: a number equal to a
    /// number or digit run; a word equal to a word, or sharing its first 5
    /// letters with one when both have at least 5.
    fn has(&self, w: &str) -> bool {
        if w.chars().any(|c| c.is_ascii_digit()) {
            return self.words.iter().chain(&self.runs).any(|c| c == w);
        }
        let head = |s: &str| s.chars().take(5).collect::<String>();
        self.words.iter().any(|c| {
            c == w || (c.chars().count() >= 5 && w.chars().count() >= 5 && head(c) == head(w))
        })
    }

    /// Whether `saved`, a stored part whose current-turn words are `stated`,
    /// corrects this read drawer: it shares a stated word with the drawer,
    /// states a word the drawer lacks (the new value), and drops a word the
    /// drawer holds (the old value).
    /// Test: `super::tests::replay_guard_overlap_tests::the_corpus_read_lines_hold_after_an_in_turn_memory_read`.
    fn corrected_by(&self, saved: &Said, stated: &[&String]) -> bool {
        stated.iter().any(|w| self.has(w))
            && stated.iter().any(|w| !self.has(w))
            && self.words.iter().any(|w| !saved.has(w))
    }
}

/// The drawers of the in-turn memory reads, each compared on its own.
struct Reads(Vec<Said>);

impl Reads {
    /// The units of `reads`, one result per line: every key and scalar of a
    /// line that parses as JSON (a page's drawers apart), else the line.
    fn of(reads: &str) -> Self {
        let mut units = Vec::new();
        for line in reads.lines() {
            match serde_json::from_str::<Value>(line) {
                Ok(page) => leaves(&page, &mut units),
                Err(_) => units.push(Said::of(line)),
            }
        }
        Self(units)
    }

    /// Whether any drawer holds the stored word `w`.
    fn has(&self, w: &str) -> bool {
        self.0.iter().any(|unit| unit.has(w))
    }
}

/// Push each string, other scalar and object key of `value` into `units`.
fn leaves(value: &Value, units: &mut Vec<Said>) {
    match value {
        Value::String(s) => units.push(Said::of(s)),
        Value::Array(items) => {
            for v in items {
                leaves(v, units);
            }
        }
        Value::Object(map) => {
            for (key, v) in map {
                units.push(Said::of(key));
                leaves(v, units);
            }
        }
        // #13543: a number, bool or null still counts, so no read word is lost.
        scalar => units.push(Said::of(&scalar.to_string())),
    }
}

/// Whether the stored text `part` is stated in `current` and takes no word
/// from `replayed` or `reads` alone: with S its set of content words, S is
/// not empty, every number in S is current, at least half of S is current,
/// no word of S is absent from `current` yet present in `replayed`, and each
/// such word a read drawer holds is held by a drawer `part` corrects.
fn part_stated(part: &str, current: &Said, replayed: &Said, reads: &Reads) -> bool {
    let mut stored = content_words(part);
    stored.sort();
    stored.dedup();
    let (stated, misses): (Vec<&String>, Vec<&String>) =
        stored.iter().partition(|w| current.has(w));
    let numbers_present = misses
        .iter()
        .all(|w| !w.chars().any(|c| c.is_ascii_digit()));
    // #13543: a word only the replayed history holds is that history's fact.
    let window_clear = !misses.iter().any(|w| replayed.has(w));
    // #13543: a read drawer's word is history too, unless this save corrects
    // that drawer with a value the turn states ("Preferred airline: Delta"
    // over a listed "Preferred airline: United").
    let saved = Said::of(part);
    let corrects = |unit: &Said| unit.corrected_by(&saved, &stated);
    let read_clear = misses
        .iter()
        .all(|w| !reads.has(w) || reads.0.iter().any(|u| u.has(w) && corrects(u)));
    !stored.is_empty()
        && numbers_present
        && window_clear
        && read_clear
        && 2 * misses.len() <= stored.len()
}

/// Whether the text `args` would store is stated in `current_text`, the
/// owner's current message, and takes no word only `replayed`, the history
/// the model is given this turn (replayed turns, recalled entries, the state
/// block), or `reads`, the turn's earlier memory reads, holds.
///
/// Why: #13543 — a save writes only what this turn says, so a fact that only
/// replayed history holds is refused even when the turn asks for a save, or
/// names part of it ("send the email to Ann" over a replayed "Ann is vegan").
/// A read drawer the save corrects lends its wording: the owner states the
/// new value, the drawer only its label.
/// What: every part of [`stored_parts`] passes [`part_stated`] against the
/// current turn's owner part, `replayed` and the drawers of `reads`
/// ([`Reads::of`]); an empty `replayed` and `reads` make those rules a no-op.
/// Test: `super::tests::replay_guard_overlap_tests::a_current_turn_sharing_only_stopwords_with_the_saved_text_is_refused`,
/// `super::tests::replay_guard_overlap_tests::a_replayed_save_beside_a_new_save_writes_only_the_new_fact`,
/// `super::tests::replay_guard_overlap_tests::a_correction_saves_the_new_value_and_refuses_the_replayed_old_one`,
/// `super::tests::replay_guard_overlap_tests::a_turn_with_no_replayed_text_skips_the_window_word_rule`,
/// `super::tests::replay_guard_overlap_tests::the_corpus_holds_every_line_at_its_labelled_layer`,
/// `super::tests::replay_guard_overlap_tests::the_corpus_read_lines_hold_after_an_in_turn_memory_read`,
/// `super::tests::replay_guard_overlap_tests::a_save_reusing_a_listed_drawer_s_wording_for_a_stated_value_writes`.
pub(super) fn stated_in(current_text: &str, replayed: &str, reads: &str, args: &Value) -> bool {
    let current = Said::of(owner_part(current_text));
    let replayed = Said::of(replayed);
    let reads = Reads::of(reads);
    stored_parts(args)
        .iter()
        .all(|part| part_stated(part, &current, &replayed, &reads))
}
