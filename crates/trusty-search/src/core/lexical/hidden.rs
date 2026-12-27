//! The disk chunks a query must leave out, found once per save (#14194).
//!
//! Why: a chunk changed since the last disk commit must not be answered from
//! disk. The pilot sent the changed ids with every query, and Tantivy looked
//! them all up again each time: about 4.6 ms per query at 999 changes.
//! What: [`HiddenDocs`] holds the internal numbers of those chunks per disk
//! segment. A save looks up only its own ids; a query walks the ready list.
//! Test: `core::lexical::tests::a_deleted_or_replaced_chunk_is_never_returned`.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use tantivy::index::SegmentId;
use tantivy::query::{ConstScorer, EmptyScorer, EnableScoring, Explanation, Query, Scorer, Weight};
use tantivy::schema::IndexRecordOption;
use tantivy::{DocId, DocSet, Score, Searcher, SegmentReader, TERMINATED};

use super::schema::Fields;

type BySegment = HashMap<SegmentId, Arc<Vec<DocId>>>;

/// Live disk chunks hidden from queries, sorted, per segment.
#[derive(Clone, Debug, Default)]
pub(super) struct HiddenDocs(Arc<BySegment>);

impl HiddenDocs {
    /// This set plus the live disk versions of `ids`.
    ///
    /// Precondition: `disk` has the segments this set was made from, or this
    /// set is empty.
    pub(super) fn with<'a>(
        &self,
        disk: &Searcher,
        fields: &Fields,
        ids: impl Iterator<Item = &'a String> + Clone,
    ) -> Result<Self> {
        let mut out: BySegment = (*self.0).clone();
        for segment in disk.segment_readers() {
            let inverted = segment.inverted_index(fields.id)?;
            let alive = segment.alive_bitset();
            let mut found = Vec::new();
            for id in ids.clone() {
                let term = fields.id_term(id);
                let Some(mut docs) = inverted.read_postings(&term, IndexRecordOption::Basic)?
                else {
                    continue;
                };
                while docs.doc() != TERMINATED {
                    if alive.is_none_or(|a| a.is_alive(docs.doc())) {
                        found.push(docs.doc());
                    }
                    docs.advance();
                }
            }
            if found.is_empty() {
                continue;
            }
            let entry = out.entry(segment.segment_id()).or_default();
            found.extend(entry.iter());
            found.sort_unstable();
            found.dedup();
            *entry = Arc::new(found);
        }
        Ok(Self(Arc::new(out)))
    }

    /// How many live disk chunks are hidden.
    pub(super) fn len(&self) -> usize {
        self.0.values().map(|docs| docs.len()).sum()
    }
}

impl Query for HiddenDocs {
    fn weight(&self, _: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        Ok(Box::new(self.clone()))
    }
}

impl Weight for HiddenDocs {
    fn scorer(&self, reader: &SegmentReader, boost: Score) -> tantivy::Result<Box<dyn Scorer>> {
        Ok(match self.0.get(&reader.segment_id()) {
            Some(docs) => Box::new(ConstScorer::new(
                SortedDocs {
                    docs: Arc::clone(docs),
                    at: 0,
                },
                boost,
            )),
            None => Box::new(EmptyScorer),
        })
    }

    fn explain(&self, _: &SegmentReader, _: DocId) -> tantivy::Result<Explanation> {
        Ok(Explanation::new("changed since the last disk commit", 0.0))
    }
}

/// A sorted list of documents as a Tantivy `DocSet`.
struct SortedDocs {
    docs: Arc<Vec<DocId>>,
    at: usize,
}

impl DocSet for SortedDocs {
    fn advance(&mut self) -> DocId {
        self.at = (self.at + 1).min(self.docs.len());
        self.doc()
    }

    fn seek(&mut self, target: DocId) -> DocId {
        self.at += self.docs[self.at..].partition_point(|d| *d < target);
        self.doc()
    }

    fn doc(&self) -> DocId {
        self.docs.get(self.at).copied().unwrap_or(TERMINATED)
    }

    fn size_hint(&self) -> u32 {
        u32::try_from(self.docs.len()).unwrap_or(u32::MAX)
    }
}
