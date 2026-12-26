//! The types, list, suggest and search answers (#14392).
//!
//! Why: browsing by type, a typeahead and a keyword search over one tree.
//! What: plain scans of the entries read by [`Okg::open`]. Every order ends
//! in the entry id, so the same tree and request give the same answer.
//! Test: `super::tests`.

use std::collections::BTreeMap;

use serde::Serialize;
use trusty_okf::format::search_fold::{fold_search, fold_search_char};

use super::page::{Page, answer};
use super::size::{MAX_FIELD, clip};
use super::{Answer, Entry, Node, Okg, OkgReadError};
use crate::ask::okg_docs::{has_term, term_starts, terms};

/// Characters of context shown before and after a hit.
const BEFORE_CHARS: usize = 80;
const AFTER_CHARS: usize = 160;
/// Folded bytes within which the terms of a query count as one passage.
const WINDOW: usize = 160;
/// Term positions looked at in one text when choosing its passage.
const MAX_POSITIONS: usize = 1_000;

/// One entity type and how many entries have it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct TypeCount {
    #[serde(rename = "type")]
    pub kind: String,
    pub count: usize,
}

/// The part of an entry a passage comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Field {
    Body,
    Description,
    Title,
}

/// The text around one hit; `before + hit + after` is the passage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Passage {
    pub field: Field,
    pub before: String,
    pub hit: String,
    pub after: String,
}

/// One entry a search found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Hit {
    #[serde(flatten)]
    pub entry: Entry,
    pub passage: Option<Passage>,
}

impl Okg {
    /// Every type with its number of entries, by name.
    /// Test: `super::tests::types_count_and_list_filters`.
    pub(crate) fn types(&self, page: &Page) -> Result<Answer<TypeCount>, OkgReadError> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for node in &self.nodes {
            *counts.entry(node.entry.kind.as_str()).or_insert(0) += 1;
        }
        let items: Vec<TypeCount> = counts
            .into_iter()
            .map(|(kind, count)| TypeCount {
                kind: kind.to_string(),
                count,
            })
            .collect();
        let key = |t: &TypeCount| t.kind.clone();
        answer(self, "types", "", page, &items, key, TypeCount::clone)
    }

    /// The entries of type `kind`, or all, by title then id.
    /// Test: `super::tests::types_count_and_list_filters`.
    pub(crate) fn list(
        &self,
        kind: Option<&str>,
        page: &Page,
    ) -> Result<Answer<Entry>, OkgReadError> {
        let mut found: Vec<&Node> = self
            .nodes
            .iter()
            .filter(|n| kind.is_none_or(|k| n.entry.kind == k))
            .collect();
        found.sort_by(|a, b| by_title(a, b));
        let args = kind.map(|k| format!("type={k}")).unwrap_or_default();
        answer(self, "list", &args, page, &found, id_of, entry_of)
    }

    /// The entries whose title has, for each word of `text`, a word starting
    /// with it; titles starting with the whole of `text` come first.
    ///
    /// Test: `super::tests::suggest_matches_any_title_word_without_accents`.
    pub(crate) fn suggest(&self, text: &str, page: &Page) -> Result<Answer<Entry>, OkgReadError> {
        let query = fold_search(text.trim());
        let wanted: Vec<&str> = words(&query).collect();
        if wanted.is_empty() {
            return Err(OkgReadError::EmptyQuery);
        }
        let fits = |n: &&Node| {
            wanted
                .iter()
                .all(|w| words(&n.folded).any(|t| t.starts_with(*w)))
        };
        let mut found: Vec<&Node> = self.nodes.iter().filter(fits).collect();
        found.sort_by(|a, b| {
            let later = |n: &Node| !n.folded.starts_with(query.as_str());
            later(a).cmp(&later(b)).then_with(|| by_title(a, b))
        });
        answer(self, "suggest", &query, page, &found, id_of, entry_of)
    }

    /// The entries holding every word of `text` at a word start in their
    /// title, description or body, those with all of them in the title
    /// first; each with the passage around its hit.
    ///
    /// Why: the word rule is the ask engine's ([`has_term`]).
    /// Test: `super::tests::search_shows_the_passage_around_the_hit`,
    /// `super::tests::search_needs_every_word`.
    pub(crate) fn search(&self, text: &str, page: &Page) -> Result<Answer<Hit>, OkgReadError> {
        let wanted = terms(&fold_search(text));
        if wanted.is_empty() {
            return Err(OkgReadError::EmptyQuery);
        }
        // (a word is not in the title, the entry)
        let mut found: Vec<(bool, &Node)> = Vec::new();
        for node in &self.nodes {
            let missing: Vec<&str> = wanted
                .iter()
                .map(String::as_str)
                .filter(|w| !has_term(&node.folded, w))
                .collect();
            let elsewhere = missing.is_empty() || {
                let rest = [fold_search(&node.description), fold_search(&node.body)];
                missing.iter().all(|w| rest.iter().any(|t| has_term(t, w)))
            };
            if elsewhere {
                found.push((!missing.is_empty(), node));
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| by_title(a.1, b.1)));
        let args = wanted.join(" ");
        let show = |f: &(bool, &Node)| Hit {
            entry: f.1.entry.clone(),
            passage: passage_of(f.1, &wanted),
        };
        let key = |f: &(bool, &Node)| f.1.entry.id.clone();
        answer(self, "search", &args, page, &found, key, show)
    }
}

/// The title order: folded title, then id.
fn by_title(a: &Node, b: &Node) -> std::cmp::Ordering {
    (&a.folded, &a.entry.id).cmp(&(&b.folded, &b.entry.id))
}

fn id_of(node: &&Node) -> String {
    node.entry.id.clone()
}

fn entry_of(node: &&Node) -> Entry {
    node.entry.clone()
}

/// The runs of letters and digits of `s`.
fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// The passage of the first text of `node` that holds a term: the body, then
/// the description, then the title.
fn passage_of(node: &Node, wanted: &[String]) -> Option<Passage> {
    [
        (Field::Body, node.body.as_str()),
        (Field::Description, node.description.as_str()),
        (Field::Title, node.entry.title.as_str()),
    ]
    .into_iter()
    .find_map(|(field, text)| passage(field, text, wanted))
}

/// The passage of `text` around the place holding the most of `wanted`.
///
/// What: folds `text` with a map back to its own offsets, takes the first
/// term position with the most distinct terms within [`WINDOW`], and returns
/// that term as written with the text on both sides, line breaks as spaces.
/// The marks on its last letter belong to it, so it is cut at [`MAX_FIELD`].
/// Test: `super::tests::search_shows_the_passage_around_the_hit`,
/// `super::tests::a_passage_keeps_the_text_as_written`,
/// `super::tests::a_hit_with_many_marks_does_not_block_the_pages`.
fn passage(field: Field, text: &str, wanted: &[String]) -> Option<Passage> {
    let mut folded = String::with_capacity(text.len());
    // For each folded byte, the offset in `text` of the character it is from.
    let mut origin: Vec<usize> = Vec::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        fold_search_char(c, &mut folded);
        origin.resize(folded.len(), at);
    }
    let mut places: Vec<(usize, usize)> = Vec::new();
    for (n, term) in wanted.iter().enumerate() {
        let starts = term_starts(&folded, term).take(MAX_POSITIONS);
        places.extend(starts.map(|at| (at, n)));
    }
    places.sort_unstable();
    // (distinct terms, position, term)
    let mut best: Option<(usize, usize, usize)> = None;
    for (i, &(at, term)) in places.iter().enumerate() {
        let mut held: Vec<usize> = Vec::new();
        for &(_, n) in places[i..].iter().take_while(|p| p.0 <= at + WINDOW) {
            if !held.contains(&n) {
                held.push(n);
            }
        }
        if best.is_none_or(|b| held.len() > b.0) {
            best = Some((held.len(), at, term));
        }
        if held.len() == wanted.len() {
            break;
        }
    }
    let (_, at, term) = best?;
    let start = *origin.get(at)?;
    let last = *origin.get((at + wanted.get(term)?.len()).checked_sub(1)?)?;
    let from = text[..start]
        .char_indices()
        .rev()
        .take(BEFORE_CHARS)
        .last()
        .map_or(start, |(i, _)| i);
    let end = last + marked_len(&text[last..]);
    let after: String = text[end..].chars().take(AFTER_CHARS).collect();
    Some(Passage {
        field,
        before: one_line(&text[from..start]).trim_start().to_string(),
        hit: clip(&one_line(&text[start..end]), MAX_FIELD),
        after: one_line(&after).trim_end().to_string(),
    })
}

/// The length of the first character of `s` with the marks on it.
fn marked_len(s: &str) -> usize {
    let is_mark = |c: char| {
        let mut fold = String::new();
        fold_search_char(c, &mut fold);
        fold.is_empty()
    };
    s.char_indices()
        .skip(1)
        .find(|(_, c)| !is_mark(*c))
        .map_or(s.len(), |(i, _)| i)
}

/// `s` with each run of white space as one space.
fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !c.is_whitespace() {
            out.push(c);
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out
}
