//! File-level operations on [`CodeIndexer`]: removal, lookup, and entity access.
//!
//! Why: chunk removal (single id or whole file) and entity lookups are
//! orthogonal to the search/ingest hot paths. Lifting them out keeps each
//! `impl` block focused on a single concern.
//! What: `remove_file`, the shared `drop_chunk_ids_from_memory`
//! helper (`remove_chunks_from_stores` lives in `ingest::supersede`), the #7004 force-reconciliation
//! pair `warm_chunk_ids_absent_from` / `drop_warm_chunks`, `find_chunk_id`,
//! `entities_for`, and `entity_exact_match`.
//! Test: covered by `test_remove_chunk_ids_removes_from_results`,
//! `test_entity_exact_match_*` in `indexer::tests`.

use anyhow::{Context, Result};
use std::sync::atomic::Ordering;

use crate::core::chunker::RawChunk;
use crate::core::entity::EntityType;

use super::{build_compact_snippet, raw_to_code_chunk, CodeChunk, CodeIndexer, RedbChunkDelete};

/// #8976: test-only fault seam. `remove_file_no_kg_rebuild` fails, before it
/// removes anything, for each `(index_id, file)` pair listed here. Keyed by
/// index id so concurrent tests never see each other's faults.
#[cfg(test)]
pub(crate) static TEST_FAIL_REMOVE: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

/// A resolved `path_prefix` filter for corpus enumeration (#7677).
///
/// Why: both `list_chunks` pagination modes need the identical "is this chunk
/// under the prefix?" test, and both must resolve an absolute prefix and a
/// pre-#402 absolute `RawChunk::file` to the root-relative form the comparison
/// is defined on. One type owns that resolution so the two modes cannot drift.
/// What: `None` prefix retains everything. Otherwise the prefix is normalized
/// against `root_path` via the same helper `search`'s `path_prefix` uses, and
/// each candidate is matched by `path_match::matches_file` — segment-boundary
/// matching, so `"foo"` rejects a sibling `"foobar/"`.
/// Test: `list_chunks_path_prefix_rejects_a_sibling_prefix`.
struct PrefixScope {
    /// Root-relative prefix, or `None` for "retain everything".
    prefix: Option<String>,
    /// `root_path` as a string, for stripping an absolute candidate.
    root: String,
}

impl PrefixScope {
    fn new(path_prefix: Option<&str>, root_path: &std::path::Path) -> Self {
        Self {
            prefix: path_prefix.map(|p| super::search::path_filter::normalize_prefix(p, root_path)),
            root: root_path.to_string_lossy().into_owned(),
        }
    }

    /// Collect the chunks this scope admits, in iteration order.
    fn retain<'a>(&self, chunks: impl Iterator<Item = &'a RawChunk>) -> Vec<&'a RawChunk> {
        let Some(prefix) = self.prefix.as_deref() else {
            return chunks.collect();
        };
        chunks
            .filter(|c| {
                // Pre-#402 chunks stored an absolute `file`; the prefix is
                // compared root-relative, so both forms resolve here.
                let candidate = match c.file.strip_prefix(self.root.as_str()) {
                    Some(rest) => rest.trim_start_matches('/'),
                    None => c.file.as_str(),
                };
                crate::core::store::path_match::matches_file(candidate, Some(prefix), &[])
            })
            .collect()
    }
}

/// The earliest chunk of a file whose path ends with `file_suffix`, and of
/// `function` when one is given.
///
/// Test: `similar_during_a_slow_refill_is_retryable`.
pub(super) fn earliest_chunk<'a>(
    chunks: &'a std::collections::HashMap<String, RawChunk>,
    file_suffix: &str,
    function: Option<&str>,
) -> Option<&'a RawChunk> {
    chunks
        .values()
        .filter(|c| c.file.ends_with(file_suffix))
        .filter(|c| function.is_none_or(|f| c.function_name.as_deref() == Some(f)))
        .min_by_key(|c| c.start_line)
}

impl CodeIndexer {
    /// Find a chunk whose `file` ends with `file_suffix` and (optionally) whose
    /// `function_name` equals `function`. When `function` is `None`, returns
    /// the lowest-line-numbered chunk in the matching file. Returns the chunk
    /// id, or `None` when nothing matches.
    pub async fn find_chunk_id(&self, file_suffix: &str, function: Option<&str>) -> Option<String> {
        self.ensure_chunks_loaded().await;
        let chunks = self.chunks.read().await;
        earliest_chunk(&chunks, file_suffix, function).map(|c| c.id.clone())
    }

    /// Snapshot every chunk in the corpus as a `CodeChunk`. Used by the
    /// quality / complexity endpoints (issue #32) which need to materialize
    /// per-chunk metrics without going through the search pipeline.
    pub async fn all_chunks(&self) -> Vec<CodeChunk> {
        self.ensure_chunks_loaded().await;
        let chunks = self.chunks.read().await;
        let root = self.chunk_roots();
        chunks
            .values()
            .map(|raw| raw_to_code_chunk(raw, 0.0, "all", None, &root))
            .collect()
    }

    /// Wait out a bounded rehydrate, then refuse when the in-memory map is not
    /// a view of the durable corpus (#6043, #5917).
    ///
    /// Why: the map every in-memory reader below returns is a CACHE. Idle
    /// eviction empties it, and `ensure_chunks_loaded` returns on a bounded
    /// budget whether or not the detached rehydrate committed — so a reader
    /// that skips this guard publishes an empty or partial map as the whole
    /// corpus. `grep` answered `{matches: [], total: 0}` and `call_chain`
    /// answered `404 entry point not found` for a symbol that exists.
    /// What: retries `ensure_chunks_loaded` on the same
    /// [`REHYDRATE_RACE_RETRIES`](crate::core::indexer::search::lanes::REHYDRATE_RACE_RETRIES)
    /// budget the read lanes use (~27s at the defaults), so a large cold index
    /// that is merely slow to rehydrate is served rather than refused. A
    /// RECORDED read failure is reported first and by name — it will not clear
    /// by waiting, and the caller needs the fault, not "still evicted".
    /// Test: `enumerate_chunks_errors_when_rehydrate_did_not_commit`,
    /// `enumerate_chunks_waits_out_a_rehydrate_that_outlasts_one_budget`,
    /// `grep_over_an_unreadable_corpus_returns_503_naming_the_index`.
    pub(super) async fn ensure_corpus_view_is_current(&self) -> Result<()> {
        // #14545: with the corpus taken out, no wait makes the map current.
        self.refuse_if_corpus_unloaded()?;
        let mut corpus_view_is_current = false;
        for _ in 0..crate::core::indexer::search::lanes::REHYDRATE_RACE_RETRIES {
            self.ensure_chunks_loaded().await;
            if !self.chunks_evicted.load(Ordering::Relaxed) {
                corpus_view_is_current = true;
                break;
            }
        }
        // #5917: a read that FAILED is not a read that is slow. Report the
        // fault by name before falling back to the generic refusal below.
        if let Some(err) = self.corpus_read_fault.error(&self.index_id) {
            return Err(anyhow::Error::new(err));
        }
        if !corpus_view_is_current {
            anyhow::bail!(
                "index '{}': the in-memory chunk map was evicted and has not been \
                 repopulated after {} bounded waits — the durable corpus read either \
                 failed or is still in flight, so reading it now would report a \
                 partial corpus as the whole one (see #6043, #5917). Retry once the \
                 rehydrate commits.",
                self.index_id,
                crate::core::indexer::search::lanes::REHYDRATE_RACE_RETRIES,
            );
        }
        Ok(())
    }

    /// Snapshot every `RawChunk` in the corpus (issue #76).
    ///
    /// Why: the `get_call_chain` tool needs the full source body and doc
    /// comments of every candidate function, not the projected `CodeChunk`
    /// shape returned by [`Self::all_chunks`]. Returning `RawChunk` clones
    /// keeps the read lock window tiny and lets the caller process chunks
    /// without holding any indexer lock.
    /// What: clones every `RawChunk` while briefly holding the read lock.
    ///
    /// Errors when the in-memory map is not a view of the corpus — #5917 made
    /// this fallible because `grep` and `call_chain` were its only production
    /// callers, and both reported an unreadable corpus as an answer: an empty
    /// match set, and a real symbol declared nonexistent. grep now lists files
    /// through `indexed_file_set` instead (#8266).
    /// Test: covered by `service::call_chain::tests`;
    /// `grep_over_an_unreadable_corpus_returns_503_naming_the_index` and
    /// `call_chain_over_an_unreadable_corpus_is_503_not_404` cover the refusal.
    pub async fn raw_chunks_snapshot(&self) -> Result<Vec<RawChunk>> {
        self.ensure_corpus_view_is_current().await?;
        let chunks = self.chunks.read().await;
        Ok(chunks.values().cloned().collect())
    }

    /// Paginated snapshot of chunks in a stable order (file path, then
    /// `start_line`). Used by `GET /indexes/:id/chunks?offset=&limit=` and the
    /// `list_chunks` MCP tool for batch iteration over the corpus.
    ///
    /// Why: clients (sidecar analyzers, external tooling) need to page through
    /// every chunk without loading the entire corpus into memory at once.
    /// Deterministic ordering is required so successive pages don't overlap or
    /// skip rows when the underlying `HashMap` re-shuffles between calls.
    /// What: collects every `RawChunk`, sorts by `(file, start_line, end_line)`
    /// for a total order, slices `[offset .. offset+limit]`, and materializes
    /// each into a `CodeChunk` (same shape as `all_chunks`). Returns
    /// `(total_chunks, page)` so the caller can serialize the `total` field
    /// without a second pass.
    /// Test: `test_enumerate_chunks_paginates_stable_order` indexes a couple of
    /// files, pages through them, and asserts no overlap and full coverage;
    /// `enumerate_chunks_errors_when_rehydrate_did_not_commit` covers the
    /// #6043 refusal and
    /// `enumerate_chunks_waits_out_a_rehydrate_that_outlasts_one_budget` covers
    /// the retry that keeps a healthy slow corpus out of it.
    ///
    /// Errors when the in-memory map is not a view of the corpus — see the
    /// guard below.
    pub async fn enumerate_chunks(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<(usize, Vec<CodeChunk>)> {
        self.enumerate_chunks_under(offset, limit, None).await
    }

    /// [`Self::enumerate_chunks`], optionally scoped to one `path_prefix`.
    ///
    /// Why (#7677): `list_chunks` could not answer "the chunks of file X" in
    /// one call — a caller had to seed a cursor from a prior search hit and
    /// page until it drifted out of the file. A prefix makes the enumeration
    /// itself the outline read.
    /// What: filters the corpus by `path_prefix` BEFORE ordering and slicing,
    /// so `total`, `offset`, and `limit` all describe the FILTERED set. The
    /// prefix is normalized against `root_path` and matched at a path-segment
    /// boundary, so `"foo"` does not also match a sibling `"foobar/"`. A `None`
    /// prefix is the unfiltered whole-corpus page, byte-identical to before.
    /// Test: `list_chunks_path_prefix_scopes_the_page` and
    /// `list_chunks_path_prefix_rejects_a_sibling_prefix`.
    ///
    /// Errors when the in-memory map is not a view of the corpus — see the
    /// guard below.
    pub async fn enumerate_chunks_under(
        &self,
        offset: usize,
        limit: usize,
        path_prefix: Option<&str>,
    ) -> Result<(usize, Vec<CodeChunk>)> {
        // #6043: the map this page is sliced from is a CACHE, not the corpus.
        // `ensure_chunks_loaded` waits on a bounded budget (default 9s) and
        // returns whether or not the detached rehydrate committed, and the
        // rehydrate task reports a redb read failure only to the log.
        // `chunks_evicted` stays set on every path that did not commit, so it
        // is the one place a caller can tell "this index holds nothing" apart
        // from "this map has not been filled". Reporting `chunks.len()` as
        // `total` across that gap published `total: 0` for an index holding
        // 50,929 chunks and let trusty-analyze score an empty corpus.
        //
        // The wait, the retry budget, and the refusal are shared with
        // `raw_chunks_snapshot` — see [`Self::ensure_corpus_view_is_current`].
        self.ensure_corpus_view_is_current().await?;
        let root = self.chunk_roots();
        let scope = PrefixScope::new(path_prefix, root.primary());
        let chunks = self.chunks.read().await;
        let mut ordered = scope.retain(chunks.values());
        let total = ordered.len();
        if limit == 0 || offset >= total {
            return Ok((total, Vec::new()));
        }
        ordered.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then(a.start_line.cmp(&b.start_line))
                .then(a.end_line.cmp(&b.end_line))
        });
        let end = (offset + limit).min(total);
        let page: Vec<CodeChunk> = ordered[offset..end]
            .iter()
            .map(|raw| raw_to_code_chunk(raw, 0.0, "enumerate", None, &root))
            .collect();
        Ok((total, page))
    }

    /// Cursor-paginate the chunk corpus in ascending `chunk_id` order, doing an
    /// indexed B-tree seek instead of a full-corpus scan (issue #1325).
    ///
    /// Why: [`Self::enumerate_chunks`] loads every chunk and re-sorts the whole
    /// corpus on every page request — O(N log N) per page — which times out
    /// (and 502s behind a proxy) at deep offsets on large indexes
    /// (`offset=304000`). When a durable [`CorpusStore`](crate::core::corpus::CorpusStore)
    /// is wired, this method
    /// instead seeks straight to the cursor in redb's `chunk_id`-keyed B-tree
    /// and reads one page: O(log N) + O(page) per call, so a forward scan over
    /// the whole corpus is O(N) total rather than O(N²/page). Indexers without
    /// a durable corpus (BM25-only / tests) fall back to the in-memory map,
    /// reproducing the cursor (exclusive `after`, ascending id) semantics over
    /// the same `(file, start_line, end_line)` ordering used elsewhere — note
    /// this differs from the redb path's pure `id` ordering, but both are
    /// stable total orders, which is all a cursor requires.
    /// What: returns `(total, page, next_cursor)`. `total` is the corpus chunk
    /// count (cheap `CorpusStore::chunk_count`, or the in-memory length).
    /// `page` is up to `limit` materialized [`CodeChunk`]s strictly after
    /// `after`. `next_cursor` is `Some(last_id)` when a full `limit`-sized page
    /// was returned (more rows may follow) and `None` once the page is short
    /// (end reached) — so a client loops until `next_cursor` is `None`.
    /// Test: `test_enumerate_chunks_after_cursor_pages_via_redb` and
    /// `test_enumerate_chunks_after_cursor_in_memory_fallback` cover the happy
    /// paths. The #6043 read-failure arms have no direct unit test: redb enters
    /// its "Previous I/O error occurred" state only through a real I/O fault,
    /// and `CorpusStore::open` materializes every table eagerly, so neither a
    /// missing table nor a corrupted-after-open database is reachable from a
    /// fixture. They are covered indirectly by
    /// `trusty_analyze::core::client::tests::short_export_against_reported_total_is_an_error`,
    /// which replays the live failure body this arm produces.
    ///
    /// Errors when the durable corpus cannot be read — see the #6043 note on
    /// the failure arms below.
    pub async fn enumerate_chunks_after(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(usize, Vec<CodeChunk>, Option<String>)> {
        let root = self.chunk_roots();
        // Durable path: indexed seek over redb, no full-corpus materialization.
        if let Some(corpus) = self.corpus.clone() {
            // #6043: the count and the rows must fail together. Reading the
            // count through `unwrap_or(0)` while the rows below returned an
            // empty page produced the worst of both — `total: 50929` beside
            // zero rows and `next_cursor: null`, which a paging client reads
            // as "the corpus is exhausted", not as "the read failed".
            let total = corpus
                .chunk_count()
                .with_context(|| format!("index '{}': chunk count read failed", self.index_id))?;
            if limit == 0 || total == 0 {
                return Ok((total, Vec::new(), None));
            }
            let after_owned = after.map(str::to_string);
            let raws = tokio::task::spawn_blocking(move || {
                corpus.chunks_after(after_owned.as_deref(), limit)
            })
            .await;
            // #6043: both arms used to `warn` and return an empty page with
            // `next_cursor: None`. That is indistinguishable from a clean end
            // of corpus, so a caller walking the cursor stopped early and
            // treated a failed read as a complete one. A redb corpus that has
            // entered its "Previous I/O error occurred" state fails every
            // range read for the process's lifetime, which is how an index
            // holding 50,929 chunks exported zero of them at HTTP 200.
            let raws = match raws {
                Ok(Ok(raws)) => raws,
                Ok(Err(e)) => {
                    return Err(e).with_context(|| {
                        format!("index '{}': cursor page read failed", self.index_id)
                    });
                }
                Err(e) => {
                    return Err(anyhow::Error::new(e).context(format!(
                        "index '{}': cursor page task panicked",
                        self.index_id
                    )));
                }
            };
            let next_cursor = if raws.len() == limit {
                raws.last().map(|r| r.id.clone())
            } else {
                None
            };
            let page: Vec<CodeChunk> = raws
                .iter()
                .map(|raw| raw_to_code_chunk(raw, 0.0, "enumerate", None, &root))
                .collect();
            return Ok((total, page, next_cursor));
        }

        // In-memory fallback (no durable corpus): reproduce the redb path's
        // cursor semantics by ordering on `chunk_id` alone, so the exclusive
        // `after` cursor is monotonic with the sort and `partition_point` finds
        // the resume point correctly. This is a different (but equally stable)
        // total order from `enumerate_chunks`'s (file, start_line) ordering —
        // the cursor path only requires internal consistency.
        self.refuse_if_corpus_unloaded()?; // #14545: detached is not empty
        self.ensure_chunks_loaded().await;
        let chunks = self.chunks.read().await;
        let total = chunks.len();
        if limit == 0 || total == 0 {
            return Ok((total, Vec::new(), None));
        }
        let mut ordered: Vec<&RawChunk> = chunks.values().collect();
        ordered.sort_by(|a, b| a.id.cmp(&b.id));
        let start = match after {
            Some(cursor) => ordered.partition_point(|r| r.id.as_str() <= cursor),
            None => 0,
        };
        let end = (start + limit).min(ordered.len());
        let slice = &ordered[start..end];
        let next_cursor = if slice.len() == limit {
            slice.last().map(|r| r.id.clone())
        } else {
            None
        };
        let page: Vec<CodeChunk> = slice
            .iter()
            .map(|raw| raw_to_code_chunk(raw, 0.0, "enumerate", None, &root))
            .collect();
        Ok((total, page, next_cursor))
    }

    /// [`Self::enumerate_chunks_after`], optionally scoped to one
    /// `path_prefix` (#7677).
    ///
    /// Why: a cursor walk must page within the filtered set, and `total` /
    /// `next_cursor` must describe that set — otherwise a client reading
    /// "107223 chunks" for a one-file scope cannot tell when it is done.
    /// What: with no prefix this IS [`Self::enumerate_chunks_after`], redb seek
    /// included. With a prefix it scans the corpus view, filters, and
    /// reproduces the cursor semantics over the same ascending-`id` total order
    /// the durable path uses. The durable seek is deliberately not used in the
    /// filtered case: `CorpusStore::chunks_after` returns `limit` UNFILTERED
    /// rows, so a post-hoc filter would return short pages and a `total` for
    /// the whole corpus. A prefix scopes to one file or directory, so the scan
    /// it replaces the seek with is bounded by corpus size once per page, not
    /// per row returned.
    /// Test: `list_chunks_path_prefix_cursor_pages_within_the_scope`.
    ///
    /// Errors when the in-memory map is not a view of the corpus (#6043).
    pub async fn enumerate_chunks_after_under(
        &self,
        after: Option<&str>,
        limit: usize,
        path_prefix: Option<&str>,
    ) -> Result<(usize, Vec<CodeChunk>, Option<String>)> {
        if path_prefix.is_none() {
            return self.enumerate_chunks_after(after, limit).await;
        }
        self.ensure_corpus_view_is_current().await?;
        let root = self.chunk_roots();
        let scope = PrefixScope::new(path_prefix, root.primary());
        let chunks = self.chunks.read().await;
        let mut ordered = scope.retain(chunks.values());
        let total = ordered.len();
        if limit == 0 || total == 0 {
            return Ok((total, Vec::new(), None));
        }
        ordered.sort_by(|a, b| a.id.cmp(&b.id));
        let start = match after {
            Some(cursor) => ordered.partition_point(|r| r.id.as_str() <= cursor),
            None => 0,
        };
        let end = (start + limit).min(ordered.len());
        let slice = &ordered[start..end];
        let next_cursor = if slice.len() == limit {
            slice.last().map(|r| r.id.clone())
        } else {
            None
        };
        let page: Vec<CodeChunk> = slice
            .iter()
            .map(|raw| raw_to_code_chunk(raw, 0.0, "enumerate", None, &root))
            .collect();
        Ok((total, page, next_cursor))
    }

    /// Run an HNSW-only similarity search against a precomputed embedding,
    /// excluding `exclude_id` (typically the seed chunk). Returns up to
    /// `top_k` `CodeChunk`s with `match_reason = "vector"`. #14545: an error, not
    /// fewer rows, when the chunk map is not the whole corpus.
    pub async fn similar_by_embedding(
        &self,
        embedding: &[f32],
        top_k: usize,
        exclude_id: Option<&str>,
    ) -> Result<Vec<CodeChunk>> {
        let want = top_k.saturating_add(1).max(top_k);
        let hits = self.vector_search(embedding, want).await?;
        let chunks = self.whole_chunk_map().await?;
        let mut out = Vec::with_capacity(top_k);
        for (id, score) in hits {
            if Some(id.as_str()) == exclude_id {
                continue;
            }
            let Some(raw) = chunks.get(&id) else { continue };
            let snippet = Some(build_compact_snippet(&raw.content));
            out.push(raw_to_code_chunk(
                raw,
                score,
                "vector",
                snippet,
                &self.chunk_roots(),
            ));
            if out.len() >= top_k {
                break;
            }
        }
        Ok(out)
    }

    /// Read-only access to the entity list for a file (None if never indexed).
    ///
    /// Rehydrates an idle-evicted entity map from redb first (issue #2162).
    pub async fn entities_for(
        &self,
        file_path: &str,
    ) -> Option<Vec<crate::core::entity::RawEntity>> {
        self.ensure_bm25_entities_loaded().await;
        self.entities.read().await.get(file_path).cloned()
    }

    /// Issue #20: exact-name entity lookup. Scans the in-memory entity index
    /// for an entry whose text matches `query` (case-insensitive, trimmed) and
    /// returns the chunk_id of a chunk in that entity's file whose source line
    /// range contains the entity. Returns the first match found — fine for
    /// rank-1 BM25 injection where we just need a strong anchor.
    ///
    /// Restricted to `NamedType` and `ModulePath` entities — these are the
    /// taxonomy members that behave like symbol names. Other entity types
    /// (string literals, annotations, error variants) are noisier and should
    /// not anchor an exact-match boost.
    pub(super) async fn entity_exact_match(&self, query: &str) -> Option<String> {
        let needle = query.trim();
        if needle.is_empty() || needle.contains(' ') {
            // Multi-word queries are not symbol names; skip the exact-match path.
            return None;
        }
        // #10193: a query lane — the short query wait, not the 9 s writer
        // wait. A cold index injects nothing this query.
        if !self.await_corpus_for_query().await {
            return None;
        }
        let entities = self.entities.read().await;
        let chunks = self.chunks.read().await;
        for (file, ents) in entities.iter() {
            for ent in ents {
                if !matches!(
                    ent.entity_type,
                    EntityType::NamedType | EntityType::ModulePath
                ) {
                    continue;
                }
                if ent.text.eq_ignore_ascii_case(needle) {
                    // Find a chunk in `file` whose [start_line, end_line] contains ent.line.
                    if let Some(c) = chunks
                        .values()
                        .filter(|c| c.file == *file)
                        .find(|c| ent.line >= c.start_line && ent.line <= c.end_line)
                    {
                        return Some(c.id.clone());
                    }
                }
            }
        }
        None
    }

    /// Return the raw text content of a chunk by its ID, or `None` if the
    /// chunk is not in the corpus.
    ///
    /// Why (issue #484): `search_similar` falls back to re-embedding a chunk's
    /// text when the LRU embedding cache misses — which always happens for
    /// `skip_kg=true` indexes because the cache is only populated on commit
    /// (i.e. during reindex) and evicted entries are never restored.  This
    /// O(1) lookup lets the handler obtain the seed text without loading the
    /// full corpus snapshot.
    /// What: acquires a brief read lock on the in-memory `chunks` map (lazily
    /// rehydrating from redb if it was evicted) and returns a clone of the
    /// matching `RawChunk::content`.
    /// Test: `test_chunk_content_by_id_returns_none_for_unknown` in
    /// `indexer::tests`.
    pub async fn chunk_content_by_id(&self, chunk_id: &str) -> Option<String> {
        self.ensure_chunks_loaded().await;
        let chunks = self.chunks.read().await;
        chunks.get(chunk_id).map(|c| c.content.clone())
    }

    /// Remove every chunk belonging to a file, its entity list and its
    /// content hash WITHOUT triggering a symbol-graph rebuild (issue #848).
    ///
    /// Why: the prune pass in `service::reindex` removes multiple deleted files
    /// in a loop. Calling `remove_file` per file would trigger O(deleted_files)
    /// full KG rebuilds, which is expensive. The reindex orchestrator already
    /// rebuilds the KG once at the end of Phase 3, so the per-file rebuild is
    /// redundant. Unlike `remove_file` it does not mark the graph stale
    /// (#9179), and it drops the hash with the chunks: a hash left after them
    /// made a resumed reindex skip the file forever (#11087).
    /// What: removes chunk rows, entity row, content-hash row and their
    /// in-memory entries for `file_path`, in one redb transaction (#11087).
    /// Returns the number of chunks removed. A refused redb delete is an `Err`
    /// with every store unchanged, the hash included (#9212).
    /// Test: `prune_deleted_files_cleans_staging_corpus` in
    /// `service::reindex::tests`; the refused arm by
    /// `a_refused_prune_delete_keeps_the_file_and_withholds_the_stamps` and
    /// `a_refused_pre_commit_remove_skips_the_insert_and_withholds_the_hash`;
    /// the hash by
    /// `a_term_between_a_batch_delete_and_insert_leaves_the_file_served_after_resume`.
    pub(crate) async fn remove_file_no_kg_rebuild(&self, file_path: &str) -> Result<usize> {
        // #9212: fail closed, so prune and the batch pre-commit remove keep
        // the rows and the hash for a retry instead of dropping memory only.
        self.remove_file_no_kg_rebuild_with(file_path, RedbChunkDelete::FailClosed)
            .await
    }

    /// [`Self::remove_file_no_kg_rebuild`] with the redb-delete failure mode
    /// chosen by the caller. Every production caller passes `FailClosed`.
    /// `index_file`'s sops arm no longer comes here: it goes through
    /// `purge_file_with` → `remove_file_and_hash` (#11087).
    pub(crate) async fn remove_file_no_kg_rebuild_with(
        &self,
        file_path: &str,
        mode: RedbChunkDelete,
    ) -> Result<usize> {
        #[cfg(test)]
        if TEST_FAIL_REMOVE
            .lock()
            .is_ok_and(|f| f.contains(&(self.index_id.clone(), file_path.to_string())))
        {
            anyhow::bail!("injected remove failure for {file_path} (#8976 test seam)");
        }
        let ids = self.file_chunk_ids(file_path).await?;
        let removed = ids.len();
        match mode {
            // #11087: the hash leaves in the chunks' transaction, so no
            // committed state holds a hash whose chunks are gone.
            RedbChunkDelete::FailClosed => {
                let id = crate::core::registry::IndexId::new(self.index_id.as_str());
                self.remove_file_rows_and_hash(&id, file_path, &ids).await?;
            }
            #[cfg(test)]
            RedbChunkDelete::WarnOnly => {
                self.remove_chunks_from_stores(&ids, mode).await?;
                self.remove_file_entities(file_path).await;
            }
        }
        // NOTE: deliberately omits `self.rebuild_symbol_graph().await` —
        // the caller (prune pass) handles the rebuild once after all files.
        Ok(removed)
    }

    /// Remove every chunk belonging to a file, plus its entity list.
    ///
    /// Why: `index-file` re-indexes a file in place, but file deletion (and
    /// `FileWatcher` rename/remove events) needs to drop all of a file's
    /// chunks at once. Returns the number of chunks removed.
    /// What: when anything will leave, stamps the durable stale mark first
    /// (#8959), removes the chunks and the entity list, then marks the graph
    /// stale in memory (#9179) rather than rebuilding it. A refused redb
    /// delete is an `Err` with the chunks still in memory (#9212).
    /// Test: `index_file_and_remove_file_defer_the_symbol_graph_rebuild`,
    /// `a_deferred_rebuild_survives_a_reopen`; the refused arm by
    /// `remove_file_fails_closed_on_a_refused_redb_delete`.
    pub async fn remove_file(&self, file_path: &str) -> Result<usize> {
        // #9212: fail closed by default; `WarnOnly` is an explicit option only.
        self.remove_file_with(file_path, RedbChunkDelete::FailClosed)
            .await
    }

    /// [`Self::remove_file`] with the redb-delete failure mode chosen by the
    /// caller; `index_file`'s tombstone arm uses `FailClosed` (#8959).
    pub(crate) async fn remove_file_with(
        &self,
        file_path: &str,
        mode: RedbChunkDelete,
    ) -> Result<usize> {
        // #10209: `file_chunk_ids` reads redb when the map is still evicted,
        // so a removal during a long rehydrate still finds the file's ids.
        let ids = self.file_chunk_ids(file_path).await?;
        let removed = ids.len();
        // #9179: was a whole-corpus `rebuild_symbol_graph` per call (60 s and
        // ~1.2 GB on a 315K-chunk index); the ticker now rebuilds once per
        // burst. #8959: the guard's durable mark precedes every removal.
        let _graph_write = if removed > 0 || self.entities.read().await.contains_key(file_path) {
            Some(self.begin_graph_write().await?)
        } else {
            None
        };
        let ids = self.with_unsaved_ids(file_path, &ids); // #13905
        self.remove_chunks_from_stores(&ids, mode).await?;
        self.remove_file_entities(file_path).await;
        self.clear_unsaved([file_path]); // #13905
        Ok(removed)
    }

    /// Drop `file_path`'s entity list from memory and redb (issue #28: a
    /// restart would otherwise resurrect it into the symbol graph).
    /// #10209: under the fence, so a rehydrate cannot publish it back.
    pub(super) async fn remove_file_entities(&self, file_path: &str) {
        let _fence = self.rehydrate_write_fence().await;
        self.entities.write().await.remove(file_path);
        self.delete_entities_from_redb(file_path).await;
    }

    /// Delete a file's entity list from the durable redb corpus (issue #28).
    ///
    /// Why: `remove_file` drops the in-memory entity list; the redb store must
    /// follow or a restart would rebuild a stale symbol graph. No-op when no
    /// `CorpusStore` is wired (test / BM25-only indexers).
    /// What: runs `CorpusStore::delete_entities` on a blocking worker (redb's
    /// API is sync). Errors are logged at `warn`, never propagated —
    /// persistence cleanup must not fail a live in-memory removal.
    /// Test: covered by `tests::test_corpus_store_roundtrip` deletion paths.
    async fn delete_entities_from_redb(&self, file_path: &str) {
        let Some(corpus) = self.corpus.clone() else {
            return;
        };
        let file = file_path.to_string();
        let index_id = self.index_id.clone();
        match tokio::task::spawn_blocking(move || corpus.delete_entities(&file)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!("index '{index_id}': redb entity delete failed ({e})")
            }
            Err(e) => {
                tracing::warn!("index '{index_id}': redb entity delete task panicked ({e})")
            }
        }
    }

    /// Delete a set of chunk ids from the durable redb corpus, warn-only.
    ///
    /// Why: the test-only `RedbChunkDelete::WarnOnly` mode; every production
    /// delete uses the fallible [`Self::try_delete_chunks_from_redb`] (#9212).
    /// What: that call with the error logged, never propagated.
    /// Test: `remove_file_fails_closed_on_a_refused_redb_delete`.
    #[cfg(test)]
    pub(super) async fn delete_chunks_from_redb(&self, ids: &[String]) {
        if let Err(e) = self.try_delete_chunks_from_redb(ids).await {
            tracing::warn!("index '{}': {e:#}", self.index_id);
        }
    }

    /// Drop `ids` from the vector store and every in-memory chunk-keyed
    /// structure, leaving the durable corpus alone.
    ///
    /// Why (#7004): the reconciliation after a force promotion must not write
    /// to redb — the promoted corpus already excludes these ids, so a delete
    /// there is a write transaction that changes nothing.
    /// [`Self::remove_chunks_from_stores`] keeps the redb delete for the
    /// deletion paths, which need it.
    /// What: drops the ids from the chunk map, then best-effort `store.remove`
    /// per id (HNSW deletion is non-fatal here), then one write lock per
    /// remaining in-memory structure for the whole batch.
    /// Test: `service::reindex::prune_tests::force_rebuild_drops_chunks_for_a_deleted_file`,
    /// `a_removal_racing_a_deferred_commit_leaves_no_orphan_vector`.
    pub(super) async fn drop_chunk_ids_from_memory(&self, ids: &[String]) {
        // #8761: map before vector. A deferred-embed commit that upserts one of
        // these ids either finds it gone on its post-upsert check or upserted
        // before the `store.remove` below.
        {
            let mut chunks = self.chunks.write().await;
            for id in ids {
                chunks.remove(id);
            }
        }
        if let Some(store) = &self.store {
            store.remove_many(ids).await.ok(); // #10303: one tombstone write
        }
        {
            let mut emb = self.chunk_embeddings.write().await;
            for id in ids {
                emb.pop(id);
            }
        }
        {
            let mut bm25 = self.bm25.write().await;
            for id in ids {
                bm25.remove_document(id);
            }
        }
    }

    /// Warm chunk ids that `keep` does not contain — reconciliation candidates,
    /// not a decision (#7004).
    ///
    /// Why: a force reindex stages an EMPTY corpus, so promotion replaces the
    /// durable rows wholesale — but nothing rebuilds the warm map, the BM25
    /// index, or the vector store, all of which still carry chunks for files
    /// the rebuild did not walk. `embed_deferred_chunks_gated` enumerates the
    /// warm map, so those chunks get vectors again; `flush_corpus_to_disk`
    /// snapshots the same map, so a graceful shutdown upserts them back into
    /// the promoted corpus. Splitting the scan from the drop is what lets the
    /// caller re-confirm each candidate against the corpus first — `keep` is a
    /// snapshot, and an id can enter the warm map after it was taken.
    /// What: returns the ids under one read lock. Deliberately does NOT
    /// rehydrate an idle-evicted map: an empty warm map holds nothing stale,
    /// and both leak paths above read that same map.
    /// Test: `service::reindex::prune_tests::force_rebuild_drops_chunks_for_a_deleted_file`.
    pub(crate) async fn warm_chunk_ids_absent_from(
        &self,
        keep: &std::collections::HashSet<String>,
    ) -> Vec<String> {
        let chunks = self.chunks.read().await;
        chunks
            .keys()
            .filter(|id| !keep.contains(id.as_str()))
            .cloned()
            .collect()
    }

    /// Drop `ids` from the warm state, and with them the entity list of every
    /// file that keeps no chunk (#7004). Returns how many chunks went.
    ///
    /// Why: the force reconciliation's destructive half, kept separate from
    /// [`Self::warm_chunk_ids_absent_from`] so the caller can re-confirm the
    /// candidates against the durable corpus in between.
    /// What: resolves each id's file under one read lock, drops the ids via
    /// [`Self::drop_chunk_ids_from_memory`], then removes the entity list of
    /// each file no surviving warm chunk still claims. Never touches redb.
    /// Test: `service::reindex::prune_tests::force_rebuild_drops_chunks_for_a_deleted_file`
    /// and `force_rebuild_drops_chunks_for_a_file_outside_the_include_set`.
    pub(crate) async fn drop_warm_chunks(&self, ids: &[String]) -> usize {
        if ids.is_empty() {
            return 0;
        }
        let dropped_files: std::collections::HashSet<String> = {
            let chunks = self.chunks.read().await;
            ids.iter()
                .filter_map(|id| chunks.get(id).map(|c| c.file.clone()))
                .collect()
        };
        self.drop_chunk_ids_from_memory(ids).await;
        if !dropped_files.is_empty() {
            // A file keeps its entity list while ANY of its chunks survives.
            let orphaned: Vec<String> = {
                let chunks = self.chunks.read().await;
                let surviving: std::collections::HashSet<&str> =
                    chunks.values().map(|c| c.file.as_str()).collect();
                dropped_files
                    .into_iter()
                    .filter(|f| !surviving.contains(f.as_str()))
                    .collect()
            };
            if !orphaned.is_empty() {
                let mut entities = self.entities.write().await;
                for file in &orphaned {
                    entities.remove(file);
                }
            }
        }
        ids.len()
    }

    /// Empty every chunk-keyed structure so the caller can rebuild the corpus
    /// from source, WITHOUT touching the vector store (#6581).
    ///
    /// Why: M005 is a corpus clear plus a full re-chunk (owner ruling
    /// 2026-09-05), and the re-chunk changes every named chunk's primary key.
    /// Clearing first is also what makes `TRUSTY_MAX_CHUNKS` behave exactly as
    /// it does on a fresh index — `commit_parsed_batch`'s cap pre-filter decides
    /// by `corpus.contains_key(&chunk.id)`, so re-ingesting new keys on top of a
    /// still-populated corpus would count the whole corpus twice and drop the
    /// tail. It deliberately does NOT go through `remove_chunks_from_stores`,
    /// which removes the HNSW entry too: those vectors are what the migration
    /// hands back to the re-chunked chunks instead of embedding them again.
    /// What: clears the in-memory chunk map, the embedding LRU, the BM25 index
    /// and the per-file entity map, then deletes every chunk row, every entity
    /// row and the whole persisted KG from redb. The KG must go with them —
    /// a persisted node carries a `chunk_id`, and the format stamp would still
    /// compare current over keys that no longer exist. Returns the number of
    /// chunk rows dropped.
    /// Test: `core::migration::m005::tests::m005_rechunks_the_whole_corpus`.
    pub(crate) async fn clear_corpus_for_rechunk(&self) -> Result<usize> {
        self.ensure_chunks_loaded().await;
        self.ensure_bm25_entities_loaded().await;
        // #10209: a rehydrate must not republish the rows cleared below.
        let _fence = self.rehydrate_write_fence().await;
        // The DURABLE corpus is the authority on what exists. The in-memory map
        // can legitimately be empty on an index that has never served a query,
        // so deriving the id list from it would delete nothing and leave the old
        // rows beside the new ones.
        let mut ids: Vec<String> = {
            let chunks = self.chunks.read().await;
            chunks.keys().cloned().collect()
        };
        if let Some(corpus) = self.corpus.clone() {
            let durable = tokio::task::spawn_blocking(move || corpus.load_all_chunks())
                .await
                .map_err(|e| anyhow::anyhow!("corpus scan task panicked: {e}"))??;
            ids.extend(durable.into_iter().map(|c| c.id));
            ids.sort();
            ids.dedup();
        }
        {
            let mut chunks = self.chunks.write().await;
            chunks.clear();
        }
        {
            let mut emb = self.chunk_embeddings.write().await;
            emb.clear();
        }
        {
            let mut bm25 = self.bm25.write().await;
            for id in &ids {
                bm25.remove_document(id);
            }
        }
        self.entities.write().await.clear();
        if let Some(corpus) = self.corpus.clone() {
            tokio::task::spawn_blocking(move || -> Result<()> {
                corpus.clear_chunks_and_entities()?;
                corpus.clear_kg_graph()?;
                Ok(())
            })
            .await
            .map_err(|e| anyhow::anyhow!("corpus clear task panicked: {e}"))??;
        }
        *self.symbol_graph.write().await =
            std::sync::Arc::new(crate::core::symbol_graph::SymbolGraph::default());
        Ok(ids.len())
    }
}
