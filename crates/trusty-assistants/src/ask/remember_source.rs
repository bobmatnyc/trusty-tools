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
//! whole words, not behind a negator or refused by the sentence beside it
//! ([`refused_beside`]), and not inside a quote, fence or `>`
//! line unless a save cue outside them leads into it ([`with_asked_data`]).
//! Labels and the drawers a save replaces go through
//! [`super::remember_labels`]. A bare yes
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
use super::remember_refusal::refused_beside;

/// Stands in for a quoted, fenced or `>`-quoted region of the owner's text.
pub(super) const DATA: char = '\u{FFFC}';
/// Verbs that ask to save a quoted value later in their own sentence (#13543).
pub(super) const CUES: [&str; 9] = [
    "remember", "save", "store", "note", "memorize", "memorise", "keep", "jot", "forget",
];
/// Verbs that ask for a save only within [`LEAD_REACH`] words of the quote, as
/// `update my weekly calendar with "..."` is no request to remember (#13543).
const NEAR_CUES: [&str; 3] = ["record", "update", "correct"];
/// Words that alone make a reply's question an offer to save to memory (#13543).
const OFFER_CUES: [&str; 3] = ["remember", "memorize", "memorise"];
/// #13543: words that make a question a memory offer only beside a
/// [`MEMORY_WORDS`] word, so "Should I save the draft?" is not one.
const SAVE_VERBS: [&str; 3] = ["save", "store", "note"];
/// The memory referents a [`SAVE_VERBS`] word needs in the same question.
const MEMORY_WORDS: [&str; 2] = ["memory", "memories"];
/// How many words before a fence or `>` line are read for a cue, and before a
/// quote for a [`NEAR_CUES`] word (#13543).
const LEAD_REACH: usize = 3;
/// How many words before a span are read for a negator.
const NEGATION_REACH: usize = 4;

/// Verbs that alone ask to keep a fact: `Forget it and remember ...` (#13543).
const KEEP_VERBS: [&str; 5] = ["remember", "memorize", "memorise", "save", "store"];
/// What may stand between a negator and the verb it belongs to (#13543).
/// A `you` counts only after `want`: "can't you forget X" asks to forget.
const VERB_LINKS: [&[&str]; 10] = [
    &[],
    &["to"],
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

/// Whether the save `args` of this turn may run; `Ok` holds the drawers of its
/// `replaces` that must stay ([`remember_labels::check_replaces`]), for the
/// save to run without it.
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
) -> Result<Vec<String>, Refused> {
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
/// sit on word edges, with no negator just before it ([`negated`]). It must be
/// found outside quoted regions ([`strip_data`]) or use only regions a save
/// cue asks for ([`with_asked_data`]), so `Remember my dog is called "Rex"`
/// writes and a pasted "Remember my locker is 42." does not. A message that is
/// one `"…"` or `“…”` quotation is the owner's whole message; a lone fence or
/// `>` block stays data.
/// Test: `super::tests::remember_source_tests::a_pasted_or_quoted_remember_request_stays_data`,
/// `super::tests::remember_source_unit_tests::a_cue_earlier_in_its_sentence_asks_for_a_quoted_value`,
/// `super::tests::remember_source_unit_tests::a_quote_with_no_cue_of_its_own_sentence_stays_data`,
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
    if usable(&outside, &span) || usable(&fold(&with_asked_data(owner)), &span) {
        return Ok(());
    }
    if usable(&all, &span) {
        return Err(
            "the words sit inside a quote, fence or > line no save cue leads into".to_string(),
        );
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

/// What a [`Piece`] of the owner's message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// The owner's words outside any region.
    Own,
    /// A `"…"`, `“…”` or backtick region of one line.
    Quote,
    /// One line of a fence or one `>` line.
    Block,
}

/// A run of the owner's message, as typed, delimiters included.
struct Piece {
    kind: Kind,
    text: String,
}

/// `owner` cut into its own words and its quoted, fenced or `>`-quoted regions.
/// Quotes are `"…"` (only on a line holding an even number of them), `“…”`
/// and backticks; a line opening with `>` and the lines between ``` fences
/// are regions whole. Single quotes are apostrophes and never open one.
fn pieces(owner: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in owner.lines() {
        let lead = line.trim_start();
        let fence = lead.starts_with("```");
        if fence || fenced || lead.starts_with('>') {
            fenced ^= fence;
            out.push(Piece {
                kind: Kind::Block,
                text: line.to_string(),
            });
        } else {
            quote_pieces(line, &mut out);
        }
        out.push(Piece {
            kind: Kind::Own,
            text: "\n".to_string(),
        });
    }
    out
}

/// The [`Piece`]s of one line that is no [`Kind::Block`], into `out`.
fn quote_pieces(line: &str, out: &mut Vec<Piece>) {
    // A lone straight quote is an inch mark or a typo, not a pair.
    let paired = line.matches('"').count().is_multiple_of(2);
    let mut closing: Option<char> = None;
    let mut text = String::new();
    for c in line.chars() {
        match closing {
            Some(close) => {
                text.push(c);
                if c == close {
                    closing = None;
                    let text = std::mem::take(&mut text);
                    let kind = Kind::Quote;
                    out.push(Piece { kind, text });
                }
            }
            None => {
                closing = match c {
                    '"' if paired => Some('"'),
                    '\u{201C}' => Some('\u{201D}'),
                    '`' => Some('`'),
                    _ => None,
                };
                if closing.is_some() {
                    let text = std::mem::take(&mut text);
                    let kind = Kind::Own;
                    out.push(Piece { kind, text });
                }
                text.push(c);
            }
        }
    }
    // An unclosed quote runs to the end of its line.
    let kind = if closing.is_some() {
        Kind::Quote
    } else {
        Kind::Own
    };
    out.push(Piece { kind, text });
}

fn push_data(out: &mut String) {
    out.push(' ');
    out.push(DATA);
    out.push(' ');
}

/// `owner` with each quoted, fenced or `>`-quoted region replaced by [`DATA`]
/// ([`pieces`]).
/// Test: `super::tests::remember_source_unit_tests::strip_data_hides_each_wrapper_and_keeps_apostrophes`.
pub(super) fn strip_data(owner: &str) -> String {
    let mut out = String::new();
    for piece in pieces(owner) {
        match piece.kind {
            Kind::Own => out.push_str(&piece.text),
            Kind::Quote | Kind::Block => push_data(&mut out),
        }
    }
    out
}

/// [`strip_data`], with the regions the owner asks to save left as typed.
///
/// Why: #13543 (Architect ruling) — a quoted value after a save cue in the
/// same sentence is the owner's own request; a cue in another sentence, or
/// inside quoted data, asks for nothing.
/// What: a quote is kept when [`quote_asked`] holds for the owner's own words
/// of its sentence before it. A sentence ends at `.`, `!` or `?` (inside a
/// closing quote too), at a fence or `>` line, and at a line break, unless the
/// line ends in `:` or is followed at once by its one quote. A fence or `>`
/// line is kept when a cue stands within [`LEAD_REACH`] words before it, and
/// the block lines directly after it go with it.
/// Test: `super::tests::remember_source_unit_tests::a_cue_earlier_in_its_sentence_asks_for_a_quoted_value`,
/// `super::tests::remember_source_unit_tests::a_quote_with_no_cue_of_its_own_sentence_stays_data`.
fn with_asked_data(owner: &str) -> String {
    let mut out = String::new();
    let mut own = String::new();
    let mut sentence = String::new();
    let mut block: Option<bool> = None;
    for Piece { kind, text } in pieces(owner) {
        let asked = match kind {
            Kind::Own => {
                out.push_str(&text);
                own.push_str(&text);
                text.chars().for_each(|c| extend(&mut sentence, c));
                if !text.trim().is_empty() {
                    block = None;
                }
                continue;
            }
            Kind::Block => *block.get_or_insert_with(|| lead_cue(&own, &CUES, &NEAR_CUES)),
            Kind::Quote => {
                block = None;
                let text = sentence.trim_end();
                let gap = sentence.get(text.len()..).unwrap_or_default();
                let second = text.ends_with(DATA) && gap.contains('\n');
                if second || ends_sentence(&sentence) {
                    sentence.clear();
                }
                quote_asked(&sentence)
            }
        };
        if asked {
            out.push_str(&text);
        } else {
            push_data(&mut out);
        }
        push_data(&mut own);
        let inner = text.trim_end_matches(['"', '\u{201D}', '`']);
        if kind == Kind::Block || ends_sentence(inner) {
            sentence.clear();
        } else {
            push_data(&mut sentence);
        }
    }
    out
}

/// Adds the owner's character `c` to `sentence`, first emptied when `c` opens
/// the next one ([`with_asked_data`]).
fn extend(sentence: &mut String, c: char) {
    let text = sentence.trim_end();
    let gap = sentence.get(text.len()..).unwrap_or_default();
    let new_line = gap.contains('\n') && !text.ends_with(':');
    if (c.is_whitespace() && ends_sentence(text)) || (!c.is_whitespace() && new_line) {
        sentence.clear();
    }
    sentence.push(c);
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end().ends_with(['.', '!', '?'])
}

/// Whether the owner's words `before` a quote, of its own sentence, ask to
/// save it: a [`CUES`] word anywhere in them, or a [`NEAR_CUES`] word close by.
fn quote_asked(before: &str) -> bool {
    let folded = fold(before);
    let words: Vec<&str> = folded.split_whitespace().collect();
    (0..words.len()).any(|at| asks(&words, at, &CUES)) || lead_cue(before, &[], &NEAR_CUES)
}

/// Whether one of `cues` or `near` asks for a save within [`LEAD_REACH`] words
/// of the end of `before`, with no other region between.
/// Test: `super::tests::remember_source_tests::a_cue_verb_far_from_the_quote_does_not_lend_it_a_save`.
fn lead_cue(before: &str, cues: &[&str], near: &[&str]) -> bool {
    let folded = fold(before);
    let words: Vec<&str> = folded.split_whitespace().collect();
    (0..words.len())
        .rev()
        .take(LEAD_REACH)
        .take_while(|at| words.get(*at).is_some_and(|word| !word.contains(DATA)))
        .any(|at| asks(&words, at, cues) || asks(&words, at, near))
}

/// Whether the word `at` of `words` is one of `cues` and asks for a save: not
/// behind a negator, and a `forget` only when [`keeps`] holds.
pub(super) fn asks(words: &[&str], at: usize, cues: &[&str]) -> bool {
    let cue = words.get(at).map(|word| bare(word)).unwrap_or_default();
    let prior = words.get(..at).unwrap_or_default();
    cues.contains(&cue)
        && if cue == "forget" {
            keeps(prior)
        } else {
            !negated_after(prior, KEEP_VERBS.contains(&cue))
        }
}

/// Whether `hay` holds `span` whole-word, not behind a negator and not refused
/// by the clause or sentence beside it ([`refused_beside`]).
fn usable(hay: &str, span: &str) -> bool {
    hay.match_indices(span).any(|(at, _)| {
        let before = hay.get(..at).unwrap_or_default();
        let after = hay.get(at + span.len()..).unwrap_or_default();
        let opens =
            !(before.ends_with(char::is_alphanumeric) && span.starts_with(char::is_alphanumeric));
        let closes =
            !(after.starts_with(char::is_alphanumeric) && span.ends_with(char::is_alphanumeric));
        opens && closes && !negated(before) && !refused_beside(before, after)
    })
}

/// Whether a negator stands in the clause just before a span.
///
/// What: reads up to [`NEGATION_REACH`] words back and stops at a clause edge
/// (a word ending `. , ; : ! ?`, a lone dash or a [`DATA`] region); a save
/// withheld before a colon counts too ([`withheld_before_colon`]). `not`,
/// `no`, `never`, `without`, `nor`, `neither`, `cannot`, `…n't` and `non-`
/// count. A `forget` ends the walk: it counts unless [`keeps`] reads it as a
/// wish to keep the fact or a [`KEEP_VERBS`] word stands after it
/// (`Forget it and remember ...`).
/// Test: `super::tests::remember_source_tests::not_vegan_must_not_save_vegan`,
/// `super::tests::remember_source_unit_tests::a_negated_forget_asks_to_keep_and_a_plain_forget_does_not`,
/// `super::tests::remember_source_tests::the_corpus_has_no_false_refusal_and_no_replayed_write`.
fn negated(before: &str) -> bool {
    let words: Vec<&str> = before.split_whitespace().collect();
    negated_after(&words, false) || withheld_before_colon(&words)
}

/// Whether the sentence of a span, with `words` before it, opens with a save
/// the owner withholds, or a forget, and a colon or a spaced dash:
/// `Don't save this: X`, `Forget this - X`.
///
/// What: the last [`CUES`] word of the sentence decides. It withholds the span
/// when such a mark follows it and it does not ask for a save ([`asks`]); a
/// [`KEEP_VERBS`] word after the mark asks anew. An owner telling what he
/// cannot do (`I can't remember if I told you: X`) withholds nothing.
/// #13543: either mark ends the walk of [`negated_after`], as it may follow an
/// unrelated negator (`That's not right: X`).
/// Test: `super::tests::remember_source_unit_tests::a_withheld_save_or_a_forget_before_a_colon_saves_nothing`,
/// `super::tests::remember_source_unit_tests::a_refusal_that_points_at_the_fact_from_beside_it_saves_nothing`.
fn withheld_before_colon(words: &[&str]) -> bool {
    let mut colon = false;
    for (at, word) in words.iter().enumerate().rev() {
        if ends_sentence(word) {
            return false;
        }
        // #13543: a spaced dash leads into the text as a colon does.
        colon |= word.ends_with(':') || *word == "-";
        let cues: &[&str] = if colon { &CUES } else { &KEEP_VERBS };
        if cues.contains(&bare(word)) {
            let told = matches!(words.get(..at), Some([.., "i", told]) if is_negator(told));
            return colon && !told && !asks(words, at, &CUES);
        }
    }
    false
}

/// [`negated`] over `words`; `asked` is whether a save verb follows them.
fn negated_after(words: &[&str], mut asked: bool) -> bool {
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
/// (`before I forget`, `I always forget`, `easy to forget`).
/// Test: `super::tests::remember_source_unit_tests::a_negated_forget_asks_to_keep_and_a_plain_forget_does_not`.
fn keeps(prior: &[&str]) -> bool {
    withheld(prior)
        || matches!(
            prior,
            [.., "i" | "i'll"]
                | [.., "hate" | "tend" | "easy", "to"]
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
pub(super) fn bare(word: &str) -> &str {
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
