//! Refusals beside a fact on an ask turn (#13543).
//!
//! Why: the owner can refuse a save from the clause or sentence next to the
//! fact: `Don't save this. X`, `X. Forget it.`, `X, but don't remember it.`
//! The walk before a span ([`super::remember_source`]) ends at the clause
//! edge, so each of them saved X.
//! What: [`refused_beside`] cuts the text around the span into clauses and
//! reads only a clause that is a refusal and a pointer, nothing else
//! ([`Clause::points`]). `this` and `these` point at the text after or before
//! them; `it`, `that`, `them` and `those` only at the text before. The reach is
//! the span's own sentence and the one directly beside it, and a save request
//! for the same fact wins.
//! Test: `super::tests::remember_source_unit_tests::a_refusal_that_points_at_the_fact_from_beside_it_saves_nothing`,
//! `super::tests::remember_source_unit_tests::a_refusal_beside_the_fact_reaches_no_further_than_it_points`.

use super::remember_source::{CUES, DATA, asks, bare};

/// Words that may open a clause and say nothing about the fact.
const OPENERS: [&str; 16] = [
    "but", "and", "so", "please", "actually", "just", "now", "ok", "okay", "oh", "no", "sorry",
    "also", "then", "well", "thanks",
];
/// Words that point at the text beside their clause.
const POINTERS: [&str; 6] = ["this", "these", "that", "those", "it", "them"];
/// Words that may follow the pointer: `don't save that to memory, please`.
const TAIL: [&str; 11] = [
    "please", "down", "though", "either", "anywhere", "yet", "to", "in", "your", "my", "memory",
];
/// What stands before a save verb the owner refuses.
const REFUSALS: [&[&str]; 6] = [
    &["don't"],
    &["do", "not"],
    &["never"],
    &["don't", "ever"],
    &["i", "don't", "want", "you", "to"],
    &["i", "do", "not", "want", "you", "to"],
];
/// What stands before a `forget` that asks to forget.
const FORGETS: [&[&str]; 3] = [&[], &["i", "want", "you", "to"], &["you", "can"]];

/// What a clause that points beside itself asks for.
#[derive(Debug, Clone, Copy)]
struct Points {
    /// A save (`remember that`), else a refusal (`forget it`).
    saves: bool,
    /// The pointer is `this` or `these`, which may point at the text after it.
    ahead: bool,
}

/// One clause: its words without punctuation, and the mark that ends it.
struct Clause<'a> {
    words: Vec<&'a str>,
    /// `None` when the text stops before the clause does.
    end: Option<char>,
}

impl Clause<'_> {
    /// The clause's words after its [`OPENERS`].
    fn said(&self) -> &[&str] {
        let opening = self.words.iter().take_while(|w| OPENERS.contains(w));
        self.words.get(opening.count()..).unwrap_or_default()
    }

    fn ends_sentence(&self) -> bool {
        matches!(self.end, Some('.' | '!' | '?'))
    }

    /// Whether the clause asks for a save of its own words. A cue after an
    /// article is a noun (`the store`).
    fn asks(&self) -> bool {
        (0..self.words.len()).any(|at| {
            let noun = at
                .checked_sub(1)
                .and_then(|before| self.words.get(before))
                .is_some_and(|w| matches!(*w, "the" | "a" | "my" | "your" | "our"));
            !noun && asks(&self.words, at, &CUES)
        })
    }

    /// What the clause asks for when it is only a save verb or `forget`, a
    /// pointer and [`TAIL`] words: `don't save this file` points at a file and
    /// `I can't remember it` asks for nothing, so both are `None`.
    fn points(&self) -> Option<Points> {
        let said = self.said();
        let at = said.iter().position(|w| CUES.contains(w))?;
        let lead = said.get(..at)?;
        let rest = said.get(at + 1..)?;
        let rest = rest.strip_prefix(&["about"]).unwrap_or(rest);
        let (pointer, tail) = rest.split_first()?;
        if !POINTERS.contains(pointer) || !tail.iter().all(|w| TAIL.contains(w)) {
            return None;
        }
        let refusals: &[&[&str]] = if said.get(at) == Some(&"forget") {
            &FORGETS
        } else {
            &REFUSALS
        };
        let refuses = refusals.contains(&lead);
        let saves = !refuses && lead.first() != Some(&"i") && asks(said, at, &CUES);
        (saves || refuses).then_some(Points {
            saves,
            ahead: matches!(*pointer, "this" | "these"),
        })
    }
}

/// The clauses of the folded `text`, cut at `. ! ? , ; :` ending a word and at
/// a lone dash. The last one is the open clause at the end of `text`.
fn clauses(text: &str) -> Vec<Clause<'_>> {
    let mut out = Vec::new();
    let mut words = Vec::new();
    for word in text.split_whitespace() {
        // A quoted region is content, not punctuation.
        let kept = if word.contains(DATA) {
            word
        } else {
            bare(word)
        };
        if !kept.is_empty() {
            words.push(kept);
        }
        let last = word.trim_end_matches(['"', '\'', ')']).chars().last();
        let end = last.filter(|c| ['.', '!', '?', ',', ';', ':'].contains(c) || word == "-");
        if end.is_some() {
            let words = std::mem::take(&mut words);
            out.push(Clause { words, end });
        }
    }
    out.push(Clause { words, end: None });
    out
}

/// Whether a clause beside a span refuses its save; `before` and `after` are
/// the folded owner text on either side of the span.
///
/// Test: `super::tests::remember_source_unit_tests::a_refusal_that_points_at_the_fact_from_beside_it_saves_nothing`,
/// `super::tests::remember_source_unit_tests::a_refusal_beside_the_fact_reaches_no_further_than_it_points`.
pub(super) fn refused_beside(before: &str, after: &str) -> bool {
    let before = clauses(before);
    let after = clauses(after);
    let next = pointing_back(&after);
    let refused_next = next.is_some_and(|(_, next)| !next.saves);
    if !refused_next {
        // A later request for the fact wins over a refusal before it.
        return next.is_none() && refused_ahead(&before);
    }
    let rest = next
        .and_then(|(at, _)| after.get(at + 1..))
        .unwrap_or_default();
    let wanted_after = rest
        .iter()
        .position(|clause| !clause.said().is_empty())
        .and_then(|at| pointing_at(rest, at))
        .is_some_and(|later| later.saves);
    // `Remember X. Don't save this. Y`: the pointer is about Y.
    let about_next = next.is_some_and(|(_, next)| next.ahead)
        && rest.iter().any(|clause| !clause.said().is_empty())
        && asked_in_sentence(&before);
    !wanted_after && !about_next
}

/// The first clause of `after` that points back at the span, and its place:
/// one of the span's own sentence, or the one that opens the next sentence.
fn pointing_back(after: &[Clause<'_>]) -> Option<(usize, Points)> {
    let mut next_sentence = false;
    for (at, clause) in after.iter().enumerate() {
        if let Some(points) = pointing_at(after, at) {
            return Some((at, points));
        }
        if next_sentence && (!clause.said().is_empty() || clause.ends_sentence()) {
            return None;
        }
        next_sentence |= clause.ends_sentence();
    }
    None
}

/// [`Clause::points`] of `clauses[at]`, unless it is about the words its own
/// colon or dash leads into.
fn pointing_at(clauses: &[Clause<'_>], at: usize) -> Option<Points> {
    let clause = clauses.get(at)?;
    let leads = matches!(clause.end, Some(':' | '-'))
        && clauses
            .get(at + 1..)
            .is_some_and(|rest| rest.iter().any(|clause| !clause.said().is_empty()));
    if leads { None } else { clause.points() }
}

/// Whether a refusal of `before` points ahead at the span: in the span's own
/// sentence, or as the whole sentence before it. A save request between the
/// two, or in the span's own clause, wins.
fn refused_ahead(before: &[Clause<'_>]) -> bool {
    let mut last_sentence = false;
    for clause in before.iter().rev() {
        if clause.ends_sentence() {
            if last_sentence {
                return false;
            }
            last_sentence = true;
        }
        match clause.points() {
            Some(points) if !points.saves && points.ahead => return true,
            _ if clause.said().is_empty() => {}
            _ if last_sentence || clause.asks() => return false,
            _ => {}
        }
    }
    false
}

/// Whether the span's own sentence asks for a save before the span.
fn asked_in_sentence(before: &[Clause<'_>]) -> bool {
    before
        .iter()
        .rev()
        .take_while(|clause| !clause.ends_sentence())
        .any(Clause::asks)
}
