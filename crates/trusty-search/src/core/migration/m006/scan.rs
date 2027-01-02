//! M006 phase A: find the files that may hold superseded rows, re-chunk them
//! with the current pipeline, and plan the deletes (#12402).
//!
//! Why: #12315 found a file's rows from an earlier chunking kept beside its
//! current rows: a long function stored whole beside the windows #10481 split
//! it into, and a function's old line span beside its new one after a
//! line-shift edit. Both leave two rows of one symbol whose spans overlap, so
//! that is the candidate test. The candidate test only selects files to
//! re-chunk; what is deleted is decided by re-chunking, never by a "windows
//! cover the parent" rule.
//! What: [`candidate_files`] reads chunk ids only. [`resolve_pipelines`] names
//! the chunkings this index's write paths produce. [`build_plan`] reads each
//! candidate from disk, re-chunks it, and plans the stored ids no current
//! chunking produces, if the recorded hash or the stored text
//! ([`stale_by_content`]) proves the stored rows are those of that content. A
//! file whose rows cannot be proven stale is not planned; it is listed as kept
//! and its recorded hash is forgotten, the one write here, so the next reindex
//! re-chunks it.
//! Test: `candidate_files_selects_overlapping_spans_of_one_symbol`,
//! `m006_drops_the_stale_parent_and_keeps_the_windows`,
//! `m006_keeps_a_stale_row_with_no_stored_current_sibling`,
//! `an_unknown_window_fails_and_deletes_nothing`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};

use super::plan::{rows_digest, M006Plan, PlanFile};
use super::timing::PlanTimes;
use super::{M006Report, BATCH_SIZE};
use crate::core::chunk_id::{self, ChunkIdShape};
use crate::core::chunker::RawChunk;
use crate::core::corpus::CorpusStore;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::IndexHandle;
use crate::service::reindex::hash::hash_content;

/// Test-only fault seam: chunking the file at each path listed here fails.
#[cfg(test)]
pub(super) static TEST_FAIL_M006_CHUNK: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

/// One chunking of one file: each chunk id with its text.
type FreshChunks = HashMap<String, String>;

/// Candidate files mapped to every chunk id stored for them (#12402).
///
/// What: groups the named ids by `(file, type, name)`. A file is a candidate
/// when one group holds two distinct spans that overlap; identical spans are
/// the #6581 `::dup::` case and do not count. Ids that do not parse are never
/// listed, so they are never deleted.
/// Test: `candidate_files_selects_overlapping_spans_of_one_symbol`.
pub(super) fn candidate_files<'a>(
    ids: impl IntoIterator<Item = &'a String>,
) -> BTreeMap<String, Vec<String>> {
    let mut by_file: HashMap<String, Vec<String>> = HashMap::new();
    let mut spans: HashMap<(String, String, String), Vec<(usize, usize)>> = HashMap::new();
    for id in ids {
        let Some(parsed) = chunk_id::parse(id) else {
            continue;
        };
        by_file
            .entry(parsed.file.clone())
            .or_default()
            .push(id.clone());
        if let ChunkIdShape::Named {
            chunk_type,
            name,
            start_line,
            end_line,
        } = parsed.shape
        {
            spans
                .entry((parsed.file, chunk_type, name))
                .or_default()
                .push((start_line, end_line));
        }
    }
    let mut out = BTreeMap::new();
    for ((file, _, _), mut group) in spans {
        if out.contains_key(&file) || group.len() < 2 {
            continue;
        }
        group.sort_unstable();
        group.dedup();
        let mut reach = 0usize;
        let mut overlaps = false;
        for &(start, end) in &group {
            if reach > 0 && start <= reach {
                overlaps = true;
                break;
            }
            reach = reach.max(end);
        }
        if overlaps {
            if let Some(ids) = by_file.remove(&file) {
                out.insert(file, ids);
            }
        }
    }
    out
}

/// Which chunkings this index's write paths produce (#12402).
///
/// Why: a default index splits at the embedder window on every path. A
/// `lexical_only` index, or a deferred index with
/// `TRUSTY_DEFERRED_WINDOW_SPLIT` off, keeps chunks whole in the full reindex
/// while `index_file` and the watcher rescan still split. A row either path
/// writes is a current row.
/// What: `unsplit` is the plain parse; `windowed` is that parse split at the
/// embedder's current window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pipelines {
    pub unsplit: bool,
    pub windowed: bool,
}

/// Resolve [`Pipelines`] for `index`; `switch` is the
/// `TRUSTY_DEFERRED_WINDOW_SPLIT` value (#12402).
///
/// What: no split on the write path (no embedder or store, or the vector lane
/// skipped) is `unsplit` only. Otherwise the embedder's split window decides.
/// With the switch on, a lazy sidecar assumes the MiniLM window before it
/// reports, so `None` means the embedder never reports one and nothing splits.
/// With the switch off, `None` can mean "not reported yet": the embedder is
/// warmed once and asked again, and a window still unknown is an `Err`, since
/// re-chunking unsplit would plan the deletion of windows a later write keeps.
/// Test: `an_unknown_window_fails_and_deletes_nothing`.
pub(super) async fn resolve_pipelines(index: &IndexHandle, switch: bool) -> Result<Pipelines> {
    let indexer = index.indexer.read().await;
    if !indexer.write_path_splits() {
        return Ok(Pipelines {
            unsplit: true,
            windowed: false,
        });
    }
    let mut window = indexer.current_split_window().await?;
    if window.is_none() && !switch {
        indexer.warm_embedder().await;
        window = indexer.current_split_window().await?;
        if window.is_none() {
            anyhow::bail!(
                "M006: the embedder has not reported its input window and \
                 TRUSTY_DEFERRED_WINDOW_SPLIT is off, so the current chunking of a long \
                 chunk is unknown. Nothing was deleted; the pass retries at the next start."
            );
        }
    }
    if window.is_none() {
        return Ok(Pipelines {
            unsplit: true,
            windowed: false,
        });
    }
    // The full reindex splits exactly when `service::reindex::batch` does.
    let reindex_splits =
        !index.lexical_only && !index.skip_vector && (!index.defer_embed || switch);
    Ok(Pipelines {
        unsplit: !reindex_splits,
        windowed: true,
    })
}

/// Phase A: plan every candidate file's stale ids (#12402).
///
/// What: lists the corpus ids, selects [`candidate_files`], resolves the
/// pipelines only when there is a candidate, then per batch of
/// [`BATCH_SIZE`] files reads each through the extractor, re-chunks it, and
/// plans the stale rows [`stale_ids`] names, decided per row. A file whose
/// content has the recorded hash is planned from its ids; any other file only
/// when [`stale_by_content`] proves it. A file that is gone, cannot be read or
/// cannot be chunked is kept. Every candidate that keeps a row it may not need
/// is listed and its hash forgotten before this returns, so before the plan is
/// stored: a stop in between re-plans and states the list anew. A failed store
/// read or write is an `Err`. Polls the #3049 cancel flag at each batch. Logs
/// the [`PlanTimes`] line of the batch loop when the loop ends.
/// Test: `m006_drops_the_stale_parent_and_keeps_the_windows`,
/// `m006_drops_an_old_line_span_after_a_shift`,
/// `m006_drops_a_stale_row_when_another_current_chunk_is_unstored`,
/// `an_unindexed_edit_costs_no_window_of_the_indexed_revision`,
/// `a_file_kept_for_doubt_loses_its_duplicate_at_the_next_reindex`,
/// `a_file_absent_during_the_pass_loses_its_duplicate_when_it_returns`,
/// `a_rescanned_file_with_a_stale_hash_loses_its_duplicate`,
/// `a_file_the_chunker_fails_on_is_kept_and_its_batch_is_pruned`.
pub(super) async fn build_plan(
    index: &IndexHandle,
    corpus: &Arc<CorpusStore>,
    switch: bool,
) -> Result<(M006Plan, M006Report)> {
    let scan = Arc::clone(corpus);
    let ids = tokio::task::spawn_blocking(move || scan.list_chunk_ids())
        .await
        .context("M006: chunk id listing task panicked")?
        .context("M006: could not list the corpus chunk ids")?;
    let candidates = candidate_files(&ids);
    drop(ids);
    let mut report = M006Report {
        candidates: candidates.len(),
        ..M006Report::default()
    };
    let mut plan = M006Plan::default();
    let mut unproven: Vec<String> = Vec::new();
    // #12402: where the planning loop's time goes.
    let mut times = PlanTimes::default();
    if candidates.is_empty() {
        tracing::info!(
            "{}",
            times.line(&index.id.to_string(), 0, Default::default())
        );
        return Ok((plan, report));
    }
    let pipelines = resolve_pipelines(index, switch).await?;
    let cancel = crate::service::reindex::index_cancel_flag(&index.id);
    let roots = index.indexer.read().await.chunk_roots();
    let candidates: Vec<(String, Vec<String>)> = candidates.into_iter().collect();
    let started = Instant::now();
    for (n, batch) in candidates.chunks(BATCH_SIZE).enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(super::cancelled(index, "plan"));
        }
        let step = Instant::now();
        let reads = futures::future::join_all(batch.iter().map(|(file, _)| {
            let abs = roots.resolve_absolute(file);
            async move { super::read_source(index, &abs).await }
        }))
        .await;
        times.read += step.elapsed();
        let indexer = index.indexer.read().await;
        let mut texts: Vec<(String, String)> = Vec::with_capacity(batch.len());
        // Each readable file's content hash, and whether it is the recorded one.
        let mut hashes: HashMap<&String, (String, bool)> = HashMap::new();
        // The rows of the files whose hash proves nothing.
        let mut wanted: Vec<String> = Vec::new();
        for ((file, stored), content) in batch.iter().zip(reads) {
            let Some(text) = content else {
                report.files_skipped += 1;
                unproven.push(file.clone());
                continue;
            };
            let step = Instant::now();
            let hash = hash_content(&text);
            times.hash += step.elapsed();
            let step = Instant::now();
            let recorded = indexer.recorded_hash(file).await?;
            times.stored_hash += step.elapsed();
            let by_hash = recorded.as_ref() == Some(&hash);
            if !by_hash {
                wanted.extend(stored.iter().cloned());
            }
            hashes.insert(file, (hash, by_hash));
            texts.push((file.clone(), text));
        }
        let outputs = current_outputs(&indexer, texts, pipelines, &mut times).await?;
        drop(indexer);
        let step = Instant::now();
        let rows = stored_texts(corpus, wanted).await?;
        times.stored_rows += step.elapsed();
        for (file, stored) in batch {
            let Some((hash, by_hash)) = hashes.remove(file) else {
                continue;
            };
            let proof = match outputs.get(file) {
                Some(fresh) if by_hash => Some((stale_ids(stored, &id_sets(fresh)), None)),
                Some(fresh) => stale_by_content(stored, fresh, &rows)?,
                None => None,
            };
            let Some((found, digest)) = proof else {
                unproven.push(file.clone());
                continue;
            };
            if !found.stale.is_empty() {
                plan.files.push(PlanFile {
                    path: file.clone(),
                    content_hash: hash,
                    stale: found.stale,
                    replaced_by: found.replaced_by,
                    recheck: found.unreplaced,
                    rows_digest: digest,
                });
            } else if found.unreplaced {
                unproven.push(file.clone());
            }
        }
        if (n + 1).is_multiple_of(16) {
            tracing::info!(index_id = %index.id, files_done = (n + 1) * BATCH_SIZE, files = candidates.len(), planned = plan.stale_count(), "M006: planning");
        }
    }
    tracing::info!(
        "{}",
        times.line(&index.id.to_string(), candidates.len(), started.elapsed())
    );
    index
        .indexer
        .read()
        .await
        .keep_unproven_files(&unproven, true)
        .await
        .context("M006: could not mark the kept files for re-chunking")?;
    if !unproven.is_empty() {
        tracing::info!(index_id = %index.id, files = unproven.len(), "M006: kept every row of files whose rows are not proven stale; the next reindex re-chunks them");
    }
    report.files_unproven = unproven.len();
    report.files_planned = plan.files.len();
    report.rows_planned = plan.stale_count();
    report.files_by_content = plan.by_content_count();
    Ok((plan, report))
}

/// Each file's fresh chunks, one set per pipeline in `pipelines` (#12402).
///
/// What: `parse_files_only` (tombstone and sops handling included), then,
/// for `windowed`, `split_for_embed` over the same chunks. Every input file
/// gets an entry, so a file that parses to nothing has empty sets, except one
/// the chunker fails on, which has none. A split that reports no window after
/// [`resolve_pipelines`] found one is an `Err`. Adds the parse and split time
/// to `times`.
async fn current_outputs(
    indexer: &CodeIndexer,
    files: Vec<(String, String)>,
    pipelines: Pipelines,
    times: &mut PlanTimes,
) -> Result<HashMap<String, Vec<FreshChunks>>> {
    let mut out: HashMap<String, Vec<FreshChunks>> = files
        .iter()
        .map(|(path, _)| (path.clone(), Vec::new()))
        .collect();
    let step = Instant::now();
    let chunks = match parse(indexer, files.clone()).await {
        Ok(chunks) => chunks,
        // One failing file fails its whole batch: find it, keep the rest.
        Err(_) => {
            let mut chunks = Vec::new();
            for file in files {
                let path = file.0.clone();
                match parse(indexer, vec![file]).await {
                    Ok(more) => chunks.extend(more),
                    Err(e) => {
                        tracing::warn!(file = %path, "M006: could not chunk the file; its rows are kept ({e:#})");
                        out.remove(&path);
                    }
                }
            }
            chunks
        }
    };
    times.parse += step.elapsed();
    if pipelines.unsplit {
        push_chunks(&mut out, &chunks);
    }
    if pipelines.windowed {
        // An empty input never splits and reports no headers either.
        let any = !chunks.is_empty();
        let step = Instant::now();
        let (split, headers) = indexer.split_for_embed(chunks).await?;
        times.split += step.elapsed();
        if any && headers.is_none() {
            anyhow::bail!("M006: the embedder window became unknown during the pass");
        }
        push_chunks(&mut out, &split);
    }
    Ok(out)
}

/// The plain parse of `files`; a chunker panic is an `Err`.
async fn parse(indexer: &CodeIndexer, files: Vec<(String, String)>) -> Result<Vec<RawChunk>> {
    #[cfg(test)]
    if TEST_FAIL_M006_CHUNK
        .lock()
        .is_ok_and(|f| files.iter().any(|(path, _)| f.contains(path)))
    {
        anyhow::bail!("injected chunker failure (#12402 test seam)");
    }
    Ok(indexer.parse_files_only(files).await?.chunks)
}

/// Add one more set to each file in `out`, holding its chunks in `chunks`.
fn push_chunks(out: &mut HashMap<String, Vec<FreshChunks>>, chunks: &[RawChunk]) {
    for sets in out.values_mut() {
        sets.push(FreshChunks::new());
    }
    for chunk in chunks {
        if let Some(set) = out.get_mut(&chunk.file).and_then(|sets| sets.last_mut()) {
            set.insert(chunk.id.clone(), chunk.content.clone());
        }
    }
}

/// The ids of each chunking in `fresh`.
fn id_sets(fresh: &[FreshChunks]) -> Vec<HashSet<String>> {
    fresh
        .iter()
        .map(|set| set.keys().cloned().collect())
        .collect()
}

/// The stored text of each row of `ids`, read in one transaction.
async fn stored_texts(corpus: &Arc<CorpusStore>, ids: Vec<String>) -> Result<FreshChunks> {
    let corpus = Arc::clone(corpus);
    let rows = tokio::task::spawn_blocking(move || {
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        corpus.get_chunks(&ids)
    })
    .await
    .context("M006: chunk row read task panicked")?
    .context("M006: could not read the stored chunk rows")?;
    Ok(rows.into_iter().map(|c| (c.id, c.content)).collect())
}

/// What of a file is stale by its stored text, and the digest that lets the
/// delete check that text again; `None` when the text proves nothing (#12402).
///
/// Why: a rescan before 1.2.0 stored a file's new rows beside its old ones and
/// recorded no hash, so for exactly the files holding duplicates the hash says
/// nothing. Rows that are all of the file's current chunks do.
/// What: a chunking counts when it has a chunk and every one is stored under
/// its id with identical text. [`stale_ids`] then runs over those chunkings
/// only; an id only another chunking makes is current and stays out of it.
/// Test: `a_rescanned_file_with_no_hash_loses_its_duplicate`,
/// `a_file_with_one_chunk_not_stored_is_kept_and_counted`,
/// `a_file_with_one_chunk_of_other_text_is_kept_and_counted`.
fn stale_by_content(
    stored: &[String],
    fresh: &[FreshChunks],
    rows: &FreshChunks,
) -> Result<Option<(StaleRows, Option<String>)>> {
    let whole: Vec<HashSet<String>> = fresh
        .iter()
        .filter(|set| !set.is_empty() && set.iter().all(|(id, text)| rows.get(id) == Some(text)))
        .map(|set| set.keys().cloned().collect())
        .collect();
    if whole.is_empty() {
        return Ok(None);
    }
    let judged: Vec<String> = stored
        .iter()
        .filter(|id| {
            whole.iter().any(|set| set.contains(*id))
                || !fresh.iter().any(|set| set.contains_key(*id))
        })
        .cloned()
        .collect();
    let mut found = stale_ids(&judged, &whole);
    let current: std::collections::BTreeSet<String> = whole.into_iter().flatten().collect();
    found.replaced_by = current.into_iter().collect();
    let Some(proof) = found
        .replaced_by
        .iter()
        .chain(&found.stale)
        .map(|id| Some((id.as_str(), rows.get(id)?)))
        .collect::<Option<Vec<(&str, &String)>>>()
    else {
        return Ok(None);
    };
    let digest = rows_digest(&proof)?;
    Ok(Some((found, Some(digest))))
}

/// What [`stale_ids`] found in one file's stored ids.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StaleRows {
    /// The ids to delete.
    pub stale: Vec<String>,
    /// The stored current ids that replace them.
    pub replaced_by: Vec<String>,
    /// Some stored id is neither current nor replaced, and is kept.
    pub unreplaced: bool,
}

/// The stored ids to delete, decided per row (#12402).
///
/// Why: a file-level rule ("delete only when a whole current chunking is
/// stored") kept every stale row of a file once any one current chunk was
/// unstored: a chunk-cap drop, a pre-#10481 long function, an edit not yet
/// reindexed. A per-row rule deletes a row only where current rows already
/// replace it in full.
/// What: `fresh` holds one id set per chunking a write path produces. A
/// stored id in none of them is stale when, in one of those sets, some id of
/// the same `(file, type, name)` overlaps its span and every id that does is
/// stored. Every other stored id is kept: a fresh id, an unparseable or
/// positional id, and a row whose replacement is missing or incomplete.
/// Test: `stale_ids_deletes_only_rows_a_stored_current_sibling_replaces`,
/// `m006_keeps_a_stale_row_with_no_stored_current_sibling`,
/// `a_stale_parent_stays_until_every_window_that_replaces_it_is_stored`.
pub(super) fn stale_ids(stored: &[String], fresh: &[HashSet<String>]) -> StaleRows {
    let held: HashSet<&str> = stored.iter().map(String::as_str).collect();
    let mut by_symbol: Vec<SpansBySymbol> = Vec::new();
    for set in fresh {
        let mut symbols = SpansBySymbol::new();
        for id in set {
            if let Some((key, span)) = named_span(id) {
                symbols.entry(key).or_default().push((span, id));
            }
        }
        by_symbol.push(symbols);
    }
    let mut out = StaleRows::default();
    let mut replaced_by: HashSet<&String> = HashSet::new();
    for id in stored {
        if fresh.iter().any(|set| set.contains(id)) {
            continue;
        }
        let replacement = named_span(id).and_then(|(key, (start, end))| {
            by_symbol.iter().find_map(|symbols| {
                let over: Vec<&String> = symbols
                    .get(&key)?
                    .iter()
                    .filter(|((s, e), _)| *s <= end && start <= *e)
                    .map(|(_, id)| *id)
                    .collect();
                let whole = !over.is_empty() && over.iter().all(|id| held.contains(id.as_str()));
                whole.then_some(over)
            })
        });
        match replacement {
            Some(over) => {
                out.stale.push(id.clone());
                replaced_by.extend(over);
            }
            None => out.unreplaced = true,
        }
    }
    out.replaced_by = replaced_by.into_iter().cloned().collect();
    out
}

/// `((file, type, name), (start, end))` of a named chunk id.
type NamedSpan = ((String, String, String), (usize, usize));

/// Each `(file, type, name)` mapped to its spans and their chunk ids.
type SpansBySymbol<'a> = HashMap<(String, String, String), Vec<((usize, usize), &'a String)>>;

/// The [`NamedSpan`] of a named chunk id; `None` for any other shape.
fn named_span(id: &str) -> Option<NamedSpan> {
    let parsed = chunk_id::parse(id)?;
    match parsed.shape {
        ChunkIdShape::Named {
            chunk_type,
            name,
            start_line,
            end_line,
        } => Some(((parsed.file, chunk_type, name), (start_line, end_line))),
        _ => None,
    }
}
