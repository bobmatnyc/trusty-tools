//! Where a saved memory's words come from on an ask turn (#13543).
//!
//! Why: a fresh owner ask replays old turns to the model as plain user
//! messages, so the model can read an old "remember X" there and save it
//! again, clip "not vegan" to "vegan", or re-save a request the owner only
//! quoted. Listing what the model must not have seen never closed: each new
//! input (replay, state block, recall block, memory reads, tool output) was
//! another hole.
//! What: [`check`] holds a `memory_remember` to one positive fact. Its `text`
//! must be a verbatim span of the owner's message of THIS turn
//! ([`AskTurn::current_text`]), compared after one fixed fold ([`fold`]):
//! whole words, not behind a negator, and not inside a quote, fence or `>`
//! line unless the turn asks for a save outside them. Labels and the
//! drawers a save replaces go through [`super::remember_labels`]. A bare yes
//! has no current text; it quotes the owner's previous message only when the
//! reply before it offered a save ([`pending_save`]), and never saves the
//! yes. No current text and no pending save, a missing `text` or a `context`
//! refuses. No other history is read, so no input channel can lend a word.
//! Test: `super::tests::remember_source_tests` and
//! `super::tests::remember_source_unit_tests`.

use std::path::Path;

use serde_json::Value;

use super::live_state::ToolCallRecord;
use super::owner_turns::{AskTurn, is_approval_word, last_exchange, owner_part};
use super::remember_labels;

/// Stands in for a quoted, fenced or `>`-quoted region of the owner's text.
const DATA: char = '\u{FFFC}';
/// Words that ask for a save, read only just before a quoted region opens.
const CUES: [&str; 12] = [
    "remember", "save", "store", "note", "record", "memorize", "memorise", "keep", "jot", "forget",
    "update", "correct",
];
/// Words that alone make a reply's question an offer to save to memory (#13543).
const OFFER_CUES: [&str; 3] = ["remember", "memorize", "memorise"];
/// #13543: words that make a question a memory offer only beside a
/// [`MEMORY_WORDS`] word, so "Should I save the draft?" is not one.
const SAVE_VERBS: [&str; 3] = ["save", "store", "note"];
/// The memory referents a [`SAVE_VERBS`] word needs in the same question.
const MEMORY_WORDS: [&str; 2] = ["memory", "memories"];
/// How many words before a quote opens are read for a cue (#13543).
const LEAD_REACH: usize = 3;
/// How many words before a span are read for a negator.
const NEGATION_REACH: usize = 4;

/// Verbs that alone ask to keep a fact: `Forget it and remember ...` (#13543).
const KEEP_VERBS: [&str; 5] = ["remember", "memorize", "memorise", "save", "store"];
/// What may stand between a negator and the verb it belongs to (#13543).
/// A `you` counts only after `want`: "can't you forget X" asks to forget.
const VERB_LINKS: [&[&str]; 9] = [
    &[],
    &["ever"],
    &["let", "me"],
    &["let", "me", "ever"],
    &["ever", "let", "me"],
    &["want", "to"],
    &["want", "to", "ever"],
    &["want", "you", "to"],
    &["afford", "to"],
];

/// A refused `memory_remember`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refused {
    /// The model should retry with the owner's exact words.
    pub(super) retry_quoted: bool,
    /// The turn has no owner words to quote (an approval word alone): the
    /// model should ask the owner to restate the fact.
    pub(super) restate: bool,
    /// Why, for the log only; never shown to the model.
    pub(super) detail: String,
}

impl Refused {
    fn quoted(detail: impl Into<String>) -> Self {
        Self {
            retry_quoted: true,
            restate: false,
            detail: detail.into(),
        }
    }

    fn other(detail: impl Into<String>) -> Self {
        Self {
            retry_quoted: false,
            restate: false,
            detail: detail.into(),
        }
    }

    fn restate(detail: impl Into<String>) -> Self {
        Self {
            retry_quoted: false,
            restate: true,
            detail: detail.into(),
        }
    }
}

/// Whether the save `args` of this turn may run.
///
/// What: the owner words are the turn's current text, else `pending`
/// ([`pending_save`]) on a bare yes; `text` must quote them
/// ([`quoted_from_owner`]) and is never an approval word on a bare yes or
/// when one opens the owner's message; on a bare yes, text the pending words
/// lack refuses as a restate. Then
/// the labels ([`remember_labels::check_labels`]), then `replaces`
/// ([`remember_labels::check_replaces`]); the first failure refuses, before
/// the palace is touched. `calls` are the turn's recorded calls, which is how
/// `replaces` finds the rows a read returned.
/// Test: `super::tests::remember_source_tests::a_replayed_remember_writes_nothing_and_a_current_one_writes_once`,
/// `super::tests::remember_source_tests::a_bare_yes_confirms_the_pending_save_with_its_text`,
/// `super::tests::remember_source_tests::an_approval_word_opening_the_message_is_never_the_saved_text`,
/// `super::tests::remember_source_tests::a_yes_to_a_tool_sourced_offer_saves_nothing_and_asks_to_restate`.
pub(super) fn check(
    turn: &AskTurn,
    pending: Option<&str>,
    calls: &[ToolCallRecord],
    args: &Value,
) -> Result<(), Refused> {
    // #13543: `context` was free text next to `text`; it has no place here.
    if args.get("context").is_some() || args.get("content").is_some() {
        return Err(Refused::quoted("a save takes `text` only, not context"));
    }
    // #13543: a bare yes confirms the pending save; with no pending save it
    // has no words to quote.
    let owner = turn
        .current_text()
        .map(owner_part)
        .or(pending)
        .ok_or_else(|| Refused::restate("no current owner message for this turn"))?;
    let text = args
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| Refused::quoted("`text` is missing or not a string"))?;
    // #13543: the approval word that opens the message is the approval, never the fact.
    let opens_with_approval = owner
        .split_whitespace()
        .next()
        .is_some_and(is_approval_word);
    if is_approval_word(text) && (turn.current_text().is_none() || opens_with_approval) {
        return Err(Refused::quoted(
            "a save saves the owner's words, never the approval word",
        ));
    }
    // #13543: words the pending offer's owner message lacks (an offer built
    // from a tool result) are the owner's to restate.
    let pending_path = turn.current_text().is_none();
    quoted_from_owner(owner, text).map_err(|why| {
        if pending_path {
            Refused::restate(why)
        } else {
            Refused::quoted(why)
        }
    })?;
    remember_labels::check_labels(args).map_err(Refused::other)?;
    remember_labels::check_replaces(args, owner, calls).map_err(Refused::other)
}

/// The owner's words a bare yes in `turn` confirms a save of, when a save is
/// pending.
///
/// Why: #13543: "yes" to "Shall I remember that?" must save
/// the fact, not the word "yes"; a yes to anything else saves nothing.
/// What: `turn`'s owner message is an approval word ([`is_approval_word`],
/// the [`super::owner_turns::is_yes`] grammar) and the thread's last logged
/// reply ([`last_exchange`]) asked a question holding a save word
/// ([`offers_save`]): the owner's question of that turn is the pending text.
/// Anything else, an unreadable log included, is `None`.
/// Test: `super::tests::remember_source_tests::a_bare_yes_confirms_the_pending_save_with_its_text`,
/// `super::tests::remember_source_tests::a_bare_yes_refusal_asks_the_owner_to_restate`.
pub(super) fn pending_save(home: &Path, instance: &str, turn: &AskTurn) -> Option<String> {
    if !turn
        .owner_text()
        .map(owner_part)
        .is_some_and(is_approval_word)
    {
        return None;
    }
    match last_exchange(home, instance, turn) {
        Ok(Some((question, reply))) if offers_save(&reply) => Some(question),
        Ok(_) => None,
        Err(reason) => {
            tracing::warn!("remember: no pending save, the turn log is unreadable: {reason}");
            None
        }
    }
}

/// Whether `reply` asks the owner to confirm a save to memory: one of its
/// sentences ends in `?` and holds an [`OFFER_CUES`] word, or a
/// [`SAVE_VERBS`] word and a [`MEMORY_WORDS`] word.
/// Test: `super::tests::remember_source_tests::a_save_the_draft_offer_and_yes_stores_no_memory`.
fn offers_save(reply: &str) -> bool {
    reply
        .split_inclusive(['.', '!', '?', '\n'])
        .filter(|sentence| sentence.trim_end().ends_with('?'))
        .any(|sentence| {
            let folded = fold(sentence);
            let words: Vec<&str> = folded.split_whitespace().map(bare).collect();
            let has = |set: &[&str]| words.iter().any(|word| set.contains(word));
            has(&OFFER_CUES) || (has(&SAVE_VERBS) && has(&MEMORY_WORDS))
        })
}

/// `Ok` when `text` is a span of `owner`'s own words.
///
/// What: both are folded ([`fold`]). The span must hold a letter or digit and
/// sit on word edges, with no negator in the four words before it
/// ([`negated`]). It must be found outside quoted regions ([`strip_data`]);
/// found only inside one, it counts when a save cue stands in the few words
/// just before a quote opens ([`has_lead_cue`]), so `Remember "my locker is 42"` writes and a pasted
/// "Remember my locker is 42." does not. A message that is one `"…"` or
/// `“…”` quotation is the owner's whole message; a lone fence or `>` block
/// stays data.
/// Test: `super::tests::remember_source_tests::a_pasted_or_quoted_remember_request_stays_data`,
/// `super::tests::remember_source_tests::not_vegan_must_not_save_vegan`,
/// `super::tests::remember_source_tests::a_message_that_is_only_a_quoted_line_stays_data`.
pub(super) fn quoted_from_owner(owner: &str, text: &str) -> Result<(), String> {
    let span = fold(text);
    if !span.chars().any(char::is_alphanumeric) {
        return Err("the text holds no word".to_string());
    }
    let all = fold(owner);
    let mut outside = fold(&strip_data(owner));
    // #13543: only a message that is one quote pair is the owner's own words.
    let one_quotation = all.starts_with('"') && all.ends_with('"') && all.matches('"').count() == 2;
    if one_quotation && !outside.chars().any(char::is_alphanumeric) {
        outside = all.clone();
    }
    if usable(&outside, &span) {
        return Ok(());
    }
    if usable(&all, &span) {
        return if has_lead_cue(&outside) {
            Ok(())
        } else {
            Err(
                "the words sit inside a quote, fence or > line and the turn asks for no save"
                    .to_string(),
            )
        };
    }
    Err("the text is not a span of the owner's words in this message".to_string())
}

/// `s` folded for comparison: lower case, curly quotes and dashes made ASCII,
/// every whitespace run (a no-break space too) one space, edges trimmed.
/// Test: `super::tests::remember_source_unit_tests::fold_makes_typography_ascii_and_keeps_multibyte_text`.
pub(super) fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        let c = match c {
            '\u{2018}' | '\u{2019}' | '\u{201B}' => '\'',
            '\u{201C}' | '\u{201D}' | '\u{201E}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            other => other,
        };
        if c.is_whitespace() {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        out.extend(c.to_lowercase());
    }
    out
}

/// `owner` with each quoted, fenced or `>`-quoted region replaced by [`DATA`].
/// Quotes are `"…"` (only on a line holding an even number of them), `“…”`
/// and backticks; a line opening with `>` and the lines between ``` fences
/// are regions whole. Single quotes are apostrophes and never open one.
/// Test: `super::tests::remember_source_unit_tests::strip_data_hides_each_wrapper_and_keeps_apostrophes`.
pub(super) fn strip_data(owner: &str) -> String {
    let mut out = String::new();
    let mut fenced = false;
    for line in owner.lines() {
        let lead = line.trim_start();
        if lead.starts_with("```") {
            fenced = !fenced;
            push_data(&mut out);
        } else if fenced || lead.starts_with('>') {
            push_data(&mut out);
        } else {
            strip_quotes(line, &mut out);
        }
        out.push('\n');
    }
    out
}

fn push_data(out: &mut String) {
    out.push(' ');
    out.push(DATA);
    out.push(' ');
}

/// One line of [`strip_data`]: the text outside its quotes into `out`.
fn strip_quotes(line: &str, out: &mut String) {
    // A lone straight quote is an inch mark or a typo, not a pair.
    let paired = line.matches('"').count().is_multiple_of(2);
    let mut closing: Option<char> = None;
    for c in line.chars() {
        match closing {
            Some(close) if c == close => {
                closing = None;
                push_data(out);
            }
            Some(_) => {}
            None => match c {
                '"' if paired => closing = Some('"'),
                '\u{201C}' => closing = Some('\u{201D}'),
                '`' => closing = Some('`'),
                other => out.push(other),
            },
        }
    }
    if closing.is_some() {
        push_data(out);
    }
}

/// Whether `hay` holds `span` whole-word and not behind a negator.
fn usable(hay: &str, span: &str) -> bool {
    hay.match_indices(span).any(|(at, _)| {
        let before = hay.get(..at).unwrap_or_default();
        let after = hay.get(at + span.len()..).unwrap_or_default();
        let opens =
            !(before.ends_with(char::is_alphanumeric) && span.starts_with(char::is_alphanumeric));
        let closes =
            !(after.starts_with(char::is_alphanumeric) && span.ends_with(char::is_alphanumeric));
        opens && closes && !negated(before)
    })
}

/// Whether a negator stands in the clause just before a span.
///
/// What: reads up to [`NEGATION_REACH`] words back and stops at a clause edge
/// (a word ending `. , ; : ! ?`, a lone dash or a [`DATA`] region). `not`,
/// `no`, `never`, `without`, `nor`, `neither`, `cannot`, `…n't` and `non-`
/// count. A `forget` ends the walk: it counts unless [`keeps`] reads it as a
/// wish to keep the fact or a [`KEEP_VERBS`] word stands after it
/// (`Forget it and remember ...`).
/// Test: `super::tests::remember_source_tests::not_vegan_must_not_save_vegan`,
/// `super::tests::remember_source_unit_tests::a_negated_forget_asks_to_keep_and_a_plain_forget_does_not`,
/// `super::tests::remember_source_tests::the_corpus_has_no_false_refusal_and_no_replayed_write`.
fn negated(before: &str) -> bool {
    let words: Vec<&str> = before.split_whitespace().collect();
    let mut asked = false;
    for (at, word) in words.iter().enumerate().rev().take(NEGATION_REACH) {
        if word.ends_with(['.', ',', ';', ':', '!', '?']) || *word == "-" || word.contains(DATA) {
            return false;
        }
        // #13543: "don't let me forget X" asks for X; "forget X" does not.
        if bare(word) == "forget" {
            return !asked && !keeps(words.get(..at).unwrap_or_default());
        }
        if is_negator(word) {
            return true;
        }
        if KEEP_VERBS.contains(&bare(word)) {
            // #13543: "I don't want you to remember X" is longer than the reach.
            if withheld(words.get(..at).unwrap_or_default()) {
                return true;
            }
            asked = true;
        }
    }
    false
}

/// Whether the words `prior` to a `forget` make it a wish to keep the fact:
/// the owner withholds the forget ([`withheld`]) or tells that he forgets
/// (`before I forget`, `I always forget`).
/// Test: `super::tests::remember_source_unit_tests::a_negated_forget_asks_to_keep_and_a_plain_forget_does_not`.
fn keeps(prior: &[&str]) -> bool {
    withheld(prior)
        || matches!(
            prior,
            [.., "i" | "i'll"]
                | [
                    ..,
                    "i",
                    "always" | "often" | "usually" | "sometimes" | "will" | "might"
                ]
        )
}

/// Whether `prior` ends in a negator of the verb after it, with at most one of
/// [`VERB_LINKS`] between them: `don't`, `don't let me`, `don't want you to`.
fn withheld(prior: &[&str]) -> bool {
    VERB_LINKS.iter().any(|link| {
        prior.ends_with(link)
            && prior
                .iter()
                .rev()
                .nth(link.len())
                .is_some_and(|word| is_negator(word) && bare(word) != "no")
    })
}

/// `word` without the punctuation around it.
fn bare(word: &str) -> &str {
    word.trim_matches(|c: char| !c.is_alphanumeric())
}

fn is_negator(word: &str) -> bool {
    let word = word.trim_matches(['(', '"', '\'']);
    matches!(
        word,
        "not" | "no" | "never" | "without" | "nor" | "neither" | "cannot"
    ) || word.ends_with("n't")
        || (word.ends_with('-') && word.trim_end_matches('-') == "non")
}

/// Whether a save cue stands in the [`LEAD_REACH`] words just before a
/// [`DATA`] region of `outside` (folded, quoted regions replaced).
///
/// Why: a cue verb anywhere outside the quote (`update my calendar`) let a
/// pasted request through; only a lead-in such as `remember this: "..."` asks.
/// Test: `super::tests::remember_source_tests::a_cue_verb_far_from_the_quote_does_not_lend_it_a_save`.
fn has_lead_cue(outside: &str) -> bool {
    let words: Vec<&str> = outside.split_whitespace().collect();
    words
        .iter()
        .enumerate()
        .filter(|(_, word)| word.contains(DATA))
        .any(|(at, _)| {
            words
                .get(..at)
                .unwrap_or_default()
                .iter()
                .rev()
                .take(LEAD_REACH)
                .any(|word| CUES.contains(&bare(word)))
        })
}
