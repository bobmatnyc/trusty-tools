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
//! memory read holds unless the drawer the save `replaces`, or a read label,
//! lends it ([`Reads::lends`]). [`words`] is the tokenizer the intent check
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
}

/// One fact of an in-turn read: a drawer's content or a plain line, split at
/// ";" and ". " (#13543: a line is read per fact, never as one unit).
struct Fact {
    /// The drawer id the read gave the fact, if any.
    id: Option<String>,
    /// The words before the first ':', else before " is " or " are ".
    label: Said,
    /// The rest; all of the fact when it has no label.
    value: Said,
}

impl Fact {
    /// The fact `text`, from the drawer `id`.
    fn of(id: Option<&str>, text: &str) -> Self {
        let lower = text.to_lowercase();
        let (label, value) = lower
            .split_once(':')
            .or_else(|| {
                [" is ", " are "]
                    .iter()
                    .find_map(|sep| lower.split_once(*sep))
            })
            .unwrap_or(("", lower.as_str()));
        Self {
            id: id.map(str::to_string),
            label: Said::of(label),
            value: Said::of(value),
        }
    }

    /// Whether the fact holds `w`, in its label or its value.
    fn has(&self, w: &str) -> bool {
        self.label.has(w) || self.value.has(w)
    }

    /// Whether the fact lends its label to a part whose current-turn words
    /// are `stated`: the part states a word the fact lacks (a new or added
    /// value), or `current` states the label's last word (the owner names
    /// the slot: "my airline is United" over "Preferred airline: United").
    fn lends_label(&self, stated: &[&String], current: &Said) -> bool {
        stated.iter().any(|w| !self.has(w))
            || self
                .label
                .words
                .last()
                .is_some_and(|head| current.has(head))
    }
}

/// The in-turn memory reads: the facts of each drawer or plain line, and
/// every other key and scalar of a JSON page, which lends no word.
struct Reads {
    facts: Vec<Fact>,
    loose: Vec<Said>,
}

impl Reads {
    /// The reads of `reads`, one result per line: a line that parses as JSON
    /// gives its drawers' facts and its other leaves, else the line's facts.
    fn of(reads: &str) -> Self {
        let mut all = Self {
            facts: Vec::new(),
            loose: Vec::new(),
        };
        for line in reads.lines() {
            match serde_json::from_str::<Value>(line) {
                Ok(page) => all.leaves(&page),
                Err(_) => all.push_facts(None, line),
            }
        }
        all
    }

    /// Push each fact of `text`, read from the drawer `id`.
    fn push_facts(&mut self, id: Option<&str>, text: &str) {
        for fact in text.split(';').flat_map(|s| s.split(". ")) {
            if !fact.trim().is_empty() {
                self.facts.push(Fact::of(id, fact));
            }
        }
    }

    /// Push the facts of each drawer of `value` (an object whose `content`,
    /// else `text`, is a string; its id is `drawer_id`, else `id`), and every
    /// other key and scalar as a loose unit, so no read word is lost.
    fn leaves(&mut self, value: &Value) {
        match value {
            Value::Array(items) => items.iter().for_each(|v| self.leaves(v)),
            Value::Object(map) => {
                let body_key = ["content", "text"]
                    .into_iter()
                    .find(|k| map.get(*k).is_some_and(Value::is_string));
                if let Some(body) = body_key.and_then(|k| map.get(k)).and_then(Value::as_str) {
                    let id = map
                        .get("drawer_id")
                        .or_else(|| map.get("id"))
                        .and_then(Value::as_str);
                    self.push_facts(id, body);
                }
                for (key, v) in map {
                    self.loose.push(Said::of(key));
                    if body_key != Some(key.as_str()) {
                        self.leaves(v);
                    }
                }
            }
            Value::String(s) => self.loose.push(Said::of(s)),
            // #13543: a number, bool or null still counts, so no read word is lost.
            scalar => self.loose.push(Said::of(&scalar.to_string())),
        }
    }

    /// Whether any read holds the stored word `w`.
    fn has(&self, w: &str) -> bool {
        self.facts.iter().any(|f| f.has(w)) || self.loose.iter().any(|u| u.has(w))
    }

    /// Whether the read word `w` is lent to a part whose current-turn words
    /// are `stated` and whose call `replaces` the drawers named: a named
    /// drawer lends every word; otherwise a word only labels hold is lent by
    /// a fact whose label holds it and which [`Fact::lends_label`]. A value
    /// word of an unnamed drawer is never lent.
    fn lends(&self, w: &str, stated: &[&String], current: &Said, replaces: &[&str]) -> bool {
        // #13543: bound to the drawer the save names in `replaces`.
        let named = |f: &Fact| f.id.as_deref().is_some_and(|id| replaces.contains(&id));
        if self.facts.iter().any(|f| named(f) && f.has(w)) {
            return true;
        }
        // #13543: else only a label word, never a value word of any read.
        let is_value =
            self.facts.iter().any(|f| f.value.has(w)) || self.loose.iter().any(|u| u.has(w));
        !is_value
            && self
                .facts
                .iter()
                .any(|f| f.label.has(w) && f.lends_label(stated, current))
    }
}

/// Whether the stored text `part` is stated in `current` and takes no word
/// from `replayed` or `reads` alone: with S its set of content words, S is
/// not empty, every number in S is current, at least half of S is current,
/// no word of S is absent from `current` yet present in `replayed`, and each
/// such word a read holds is lent ([`Reads::lends`]) given `replaces`.
fn part_stated(
    part: &str,
    current: &Said,
    replayed: &Said,
    reads: &Reads,
    replaces: &[&str],
) -> bool {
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
    // #13543: a read's word is history too, unless the drawer the save names
    // in `replaces`, or a label only, lends it ("Preferred airline: Delta"
    // over a listed "Preferred airline: United").
    let read_clear = misses
        .iter()
        .all(|w| !reads.has(w) || reads.lends(w, &stated, current, replaces));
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
/// A read drawer lends every word only to a save whose `replaces` names it;
/// any other read lends only label words, never a value word.
/// What: every part of [`stored_parts`] passes [`part_stated`] against the
/// current turn's owner part, `replayed`, the facts of `reads`
/// ([`Reads::of`]) and the drawer ids of `args["replaces"]`; an empty
/// `replayed` and `reads` make those rules a no-op.
/// Test: `super::tests::replay_guard_overlap_tests::a_current_turn_sharing_only_stopwords_with_the_saved_text_is_refused`,
/// `super::tests::replay_guard_overlap_tests::a_replayed_save_beside_a_new_save_writes_only_the_new_fact`,
/// `super::tests::replay_guard_overlap_tests::a_correction_saves_the_new_value_and_refuses_the_replayed_old_one`,
/// `super::tests::replay_guard_overlap_tests::a_turn_with_no_replayed_text_skips_the_window_word_rule`,
/// `super::tests::replay_guard_overlap_tests::the_corpus_holds_every_line_at_its_labelled_layer`,
/// `super::tests::replay_guard_overlap_tests::the_corpus_read_lines_hold_after_an_in_turn_memory_read`,
/// `super::tests::replay_guard_overlap_tests::a_save_reusing_a_listed_drawer_s_wording_for_a_stated_value_writes`,
/// `super::tests::replay_guard_overlap_tests::a_save_adding_a_read_drawer_s_value_to_a_stated_fact_is_refused`,
/// `super::tests::replay_guard_overlap_tests::a_save_merging_two_read_drawers_is_refused`,
/// `super::tests::replay_guard_overlap_tests::a_copy_reorder_or_extension_of_a_read_drawer_is_refused`,
/// `super::tests::replay_guard_overlap_tests::a_save_replacing_one_drawer_cannot_borrow_another_drawer_s_value`,
/// `super::tests::replay_guard_overlap_tests::a_plain_read_line_is_read_per_fact`,
/// `super::tests::replay_guard_overlap_tests::a_save_in_a_read_drawer_s_wording_for_a_stated_value_writes`.
pub(super) fn stated_in(current_text: &str, replayed: &str, reads: &str, args: &Value) -> bool {
    let current = Said::of(owner_part(current_text));
    let replayed = Said::of(replayed);
    let reads = Reads::of(reads);
    // #13543: the drawers this save corrects, by the ids `memory_list` gave.
    let replaces: Vec<&str> = args["replaces"]
        .as_array()
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    stored_parts(args)
        .iter()
        .all(|part| part_stated(part, &current, &replayed, &reads, &replaces))
}
