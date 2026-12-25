//! `path_prefix` and `repos` as Tantivy query clauses (#14194).
//!
//! Why: the in-memory index runs `path_match::matches_chunk_id` on the id of
//! every match. As clauses the filters narrow the match itself, before top-k,
//! and add nothing to a score.
//! What: `prefix` holds every accepted prefix of the chunk id: each one ending
//! in `/`, plus each one followed by a valid chunk-id suffix (normally the file
//! path). A prefix valid only under the legacy grammar carries [`LEGACY`], so
//! a migrated index can leave it out. `dirs` holds the `/`-separated names
//! before the last one, in order, with positions.
//! Test: `core::lexical::tests::filters_equal_the_shipped_test`.

use tantivy::query::{BooleanQuery, ConstScoreQuery, EmptyQuery, PhraseQuery, Query, TermQuery};
use tantivy::schema::IndexRecordOption;
use tantivy::tokenizer::{PreTokenizedString, Token};
use tantivy::Term;

use super::schema::Fields;
use crate::core::chunk_id::{is_valid_suffix_of, ChunkIdShapes};

/// Marks a `prefix` term that only the legacy chunk-id grammar accepts.
const LEGACY: char = '\u{1}';

/// The path scope of one word query; the default accepts every chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WordFilter {
    /// Root-relative prefix, already normalized.
    pub path_prefix: Option<String>,
    pub repos: Vec<String>,
    /// Which chunk-id grammars this index may still hold.
    pub shapes: ChunkIdShapes,
}

impl Default for WordFilter {
    fn default() -> Self {
        Self {
            path_prefix: None,
            repos: Vec::new(),
            shapes: ChunkIdShapes::NewAndLegacy,
        }
    }
}

/// Terms of the `prefix` field for chunk `id`.
pub(super) fn prefix_terms(id: &str) -> Vec<String> {
    let mut out: Vec<String> = id
        .match_indices('/')
        .map(|(i, _)| id[..=i].to_string())
        .collect();
    for (i, _) in id.match_indices(':') {
        let (file, suffix) = id.split_at(i);
        if is_valid_suffix_of(file, suffix, ChunkIdShapes::NewOnly) {
            out.push(file.to_string());
        } else if is_valid_suffix_of(file, suffix, ChunkIdShapes::NewAndLegacy) {
            out.push(format!("{LEGACY}{file}"));
        }
    }
    out
}

/// A folder name as a term. The mark keeps an empty name (`a//b`) a real term.
fn dir_term(name: &str) -> String {
    format!("={name}")
}

/// The `dirs` field for chunk `id`.
pub(super) fn dir_tokens(id: &str) -> PreTokenizedString {
    let folders = id.rsplit_once('/').map(|(dirs, _)| dirs);
    let tokens = folders
        .into_iter()
        .flat_map(|d| d.split('/'))
        .enumerate()
        .map(|(position, name)| Token {
            offset_from: 0,
            offset_to: 0,
            position,
            text: dir_term(name),
            position_length: 1,
        })
        .collect();
    PreTokenizedString {
        text: String::new(),
        tokens,
    }
}

fn term(t: Term) -> Box<dyn Query> {
    Box::new(TermQuery::new(t, IndexRecordOption::Basic))
}

/// "At least one of", with a constant score of zero.
fn any_of(queries: Vec<Box<dyn Query>>) -> Box<dyn Query> {
    if queries.is_empty() {
        return Box::new(EmptyQuery);
    }
    Box::new(ConstScoreQuery::new(
        Box::new(BooleanQuery::union(queries)),
        0.0,
    ))
}

/// Required clauses equal to `filter`; empty when it accepts everything.
pub(super) fn clauses(f: &Fields, filter: &WordFilter) -> Vec<Box<dyn Query>> {
    let mut out = Vec::new();
    if let Some(p) = filter.path_prefix.as_deref().filter(|p| !p.is_empty()) {
        let mut any = vec![term(Term::from_field_text(f.prefix, p))];
        if !p.ends_with('/') {
            any.push(term(Term::from_field_text(f.prefix, &format!("{p}/"))));
            any.push(term(f.id_term(p)));
        }
        if filter.shapes == ChunkIdShapes::NewAndLegacy {
            let legacy = format!("{LEGACY}{p}");
            any.push(term(Term::from_field_text(f.prefix, &legacy)));
        }
        out.push(any_of(any));
    }
    if !filter.repos.is_empty() {
        let named = filter.repos.iter().filter(|r| !r.is_empty());
        out.push(any_of(named.map(|r| repo(f, r)).collect()));
    }
    out
}

/// `repo` as consecutive folder names: one term, or a phrase.
fn repo(f: &Fields, repo: &str) -> Box<dyn Query> {
    let mut terms: Vec<Term> = repo
        .split('/')
        .map(|n| Term::from_field_text(f.dirs, &dir_term(n)))
        .collect();
    if terms.len() == 1 {
        term(terms.remove(0))
    } else {
        Box::new(PhraseQuery::new(terms))
    }
}
