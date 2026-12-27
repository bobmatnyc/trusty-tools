//! What one word query reads: a disk view, recent changes, hidden chunks.
//!
//! Why: saves and flushes run beside queries. A query that read the parts one
//! after the other could see a chunk twice or not at all (#14194).
//! What: [`Snapshot`] is immutable and swapped whole. Tantivy scores, matches,
//! filters, sorts and cuts. Both parts are scored from one summed set of
//! statistics ([`Summed`]); equal scores are ordered by chunk id.
//! Test: `core::lexical::tests`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use tantivy::collector::sort_key::{SortByBytes, SortBySimilarityScore};
use tantivy::collector::{DocSetCollector, TopDocs};
use tantivy::query::{AllQuery, Bm25StatisticsProvider, BooleanQuery, Occur, Query, TermQuery};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{Order, Searcher, Term};

use super::filter::{self, WordFilter};
use super::hidden::HiddenDocs;
use super::schema::Fields;

/// One consistent state of the index.
pub(super) struct Snapshot {
    pub(super) fields: Fields,
    pub(super) disk: Searcher,
    pub(super) recent: Option<Searcher>,
    /// Disk versions of chunks changed since the last disk commit.
    pub(super) hidden: HiddenDocs,
}

/// Chunk, token and term counts summed over every part of a snapshot.
struct Summed<'a>(&'a [&'a Searcher]);

impl Bm25StatisticsProvider for Summed<'_> {
    fn total_num_tokens(&self, field: Field) -> tantivy::Result<u64> {
        let one = |s: &&Searcher| Bm25StatisticsProvider::total_num_tokens(*s, field);
        self.0.iter().map(one).sum()
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        let one = |s: &&Searcher| Bm25StatisticsProvider::total_num_docs(*s);
        self.0.iter().map(one).sum()
    }

    fn doc_freq(&self, term: &Term) -> tantivy::Result<u64> {
        let one = |s: &&Searcher| Bm25StatisticsProvider::doc_freq(*s, term);
        self.0.iter().map(one).sum()
    }
}

impl Snapshot {
    /// Live chunks: disk less hidden, plus recent.
    pub(super) fn live(&self) -> u64 {
        let recent = self.recent.as_ref().map_or(0, Searcher::num_docs);
        (self.disk.num_docs() + recent).saturating_sub(self.hidden.len() as u64)
    }

    /// Each part with its own query: `required`, plus "not hidden" on disk.
    fn parts(&self, required: &[Box<dyn Query>]) -> Vec<(&Searcher, BooleanQuery)> {
        let query = |hidden: Option<&HiddenDocs>| {
            let must = required.iter().map(|q| (Occur::Must, q.box_clone()));
            let not = hidden.map(|h| (Occur::MustNot, Box::new(h.clone()) as Box<dyn Query>));
            BooleanQuery::new(must.chain(not).collect())
        };
        let hidden = (self.hidden.len() > 0).then_some(&self.hidden);
        let mut parts = vec![(&self.disk, query(hidden))];
        parts.extend(self.recent.iter().map(|r| (r, query(None))));
        parts
    }

    /// Required clauses of a word query; `None` when it can match nothing.
    fn required(&self, text: &str, filter: &WordFilter) -> Option<Vec<Box<dyn Query>>> {
        let words = self.fields.body_terms(text);
        if words.is_empty() {
            return None;
        }
        let mut must: Vec<Box<dyn Query>> =
            vec![Box::new(BooleanQuery::new_multiterms_query(words))];
        must.extend(filter::clauses(&self.fields, filter));
        Some(must)
    }

    /// The best `k` chunks holding at least one word of `text`.
    pub(super) fn search(
        &self,
        text: &str,
        filter: &WordFilter,
        k: usize,
    ) -> Result<Vec<(String, f32)>> {
        let Some(required) = self.required(text, filter).filter(|_| k > 0) else {
            return Ok(Vec::new());
        };
        let searchers: Vec<&Searcher> = std::iter::once(&self.disk).chain(&self.recent).collect();
        let statistics = Summed(&searchers);
        let mut hits: Vec<(String, f32)> = Vec::new();
        for (searcher, query) in self.parts(&required) {
            let top = TopDocs::with_limit(k).order_by((
                (SortBySimilarityScore, Order::Desc),
                (SortByBytes::for_field("id"), Order::Asc),
            ));
            let found = searcher.search_with_statistics_provider(&query, &top, &statistics)?;
            for ((score, id), _) in found {
                hits.push((String::from_utf8(id.context("chunk without id")?)?, score));
            }
        }
        // Two sorted lists, one key: the order Tantivy used in each.
        hits.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        hits.truncate(k);
        Ok(hits)
    }

    /// Chunks holding every word of `text`; `None` when it has no usable word.
    pub(super) fn containing_all(&self, text: &str) -> Result<Option<BTreeSet<String>>> {
        let one = |t| Box::new(TermQuery::new(t, IndexRecordOption::Basic)) as Box<dyn Query>;
        let required: Vec<_> = self.fields.body_terms(text).into_iter().map(one).collect();
        if required.is_empty() {
            return Ok(None);
        }
        self.ids(&required).map(Some)
    }

    /// Every live chunk id.
    pub(super) fn all_ids(&self) -> Result<BTreeSet<String>> {
        self.ids(&[Box::new(AllQuery)])
    }

    fn ids(&self, required: &[Box<dyn Query>]) -> Result<BTreeSet<String>> {
        let mut out = BTreeSet::new();
        for (searcher, query) in self.parts(required) {
            let mut by_segment: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
            for a in searcher.search(&query, &DocSetCollector)? {
                by_segment.entry(a.segment_ord).or_default().push(a.doc_id);
            }
            for (segment, docs) in by_segment {
                let reader = searcher.segment_reader(segment);
                let column = reader.fast_fields().bytes("id")?.context("id column")?;
                for doc in docs {
                    let ord = column.ords().first(doc).context("chunk without id")?;
                    let mut id = Vec::new();
                    column.ord_to_bytes(ord, &mut id)?;
                    let id = String::from_utf8(id)?;
                    ensure!(!out.contains(&id), "{id} matched twice");
                    out.insert(id);
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
impl Snapshot {
    /// Every match of `text`, for the id-set comparisons.
    pub(super) fn matching(&self, text: &str, filter: &WordFilter) -> Result<BTreeSet<String>> {
        match self.required(text, filter) {
            Some(required) => self.ids(&required),
            None => Ok(BTreeSet::new()),
        }
    }
}
