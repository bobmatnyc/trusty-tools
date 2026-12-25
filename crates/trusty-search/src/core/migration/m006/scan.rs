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
//! chunking produces. Nothing here writes.
//! Test: `candidate_files_selects_overlapping_spans_of_one_symbol`,
//! `m006_drops_the_stale_parent_and_keeps_the_windows`,
//! `m006_keeps_a_stale_row_with_no_stored_current_sibling`,
//! `an_unknown_window_fails_and_deletes_nothing`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result};

use super::plan::{M006Plan, PlanFile};
use super::{content_hash, M006Report, BATCH_SIZE};
use crate::core::chunk_id::{self, ChunkIdShape};
use crate::core::chunker::RawChunk;
use crate::core::corpus::CorpusStore;
use crate::core::indexer::CodeIndexer;
use crate::core::registry::IndexHandle;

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
/// plans the stale rows [`stale_ids`] names, decided per row. A file gone
/// from disk is skipped (the reindex prune owns it); any other read failure
/// is an `Err`. Polls the #3049 cancel flag at each batch.
/// Test: `m006_drops_the_stale_parent_and_keeps_the_windows`,
/// `m006_drops_an_old_line_span_after_a_shift`,
/// `m006_drops_a_stale_row_when_another_current_chunk_is_unstored`.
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
    if candidates.is_empty() {
        return Ok((plan, report));
    }
    let pipelines = resolve_pipelines(index, switch).await?;
    let cancel = crate::service::reindex::index_cancel_flag(&index.id);
    let roots = index.indexer.read().await.chunk_roots();
    let office_cap = index.size_caps.office;
    let candidates: Vec<(String, Vec<String>)> = candidates.into_iter().collect();
    for (n, batch) in candidates.chunks(BATCH_SIZE).enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Acquire) {
            return Err(super::cancelled(index, "plan"));
        }
        let reads = futures::future::join_all(batch.iter().map(|(file, _)| {
            let abs = roots.resolve_absolute(file);
            async move {
                let content = crate::core::extract::read_content_with_cap(&abs, office_cap).await;
                (abs, content)
            }
        }))
        .await;
        let mut readable: Vec<(String, String)> = Vec::with_capacity(batch.len());
        for ((file, _), (abs, content)) in batch.iter().zip(reads) {
            let err = match content {
                Ok(text) => {
                    readable.push((file.clone(), text));
                    continue;
                }
                Err(e) => e,
            };
            // Only an affirmative "absent" skips; a probe error is unreadable.
            if matches!(tokio::fs::try_exists(&abs).await, Ok(false)) {
                report.files_skipped += 1;
                tracing::info!(index_id = %index.id, path = %abs.display(), "M006: file is gone from disk; the reindex prune owns its rows ({err})");
                continue;
            }
            anyhow::bail!(
                "M006: could not read '{}' to re-chunk it ({err}); nothing was deleted",
                abs.display()
            );
        }
        let hashes: HashMap<String, [u8; 32]> = readable
            .iter()
            .map(|(f, text)| (f.clone(), content_hash(text)))
            .collect();
        let outputs = {
            let indexer = index.indexer.read().await;
            current_outputs(&indexer, readable, pipelines).await?
        };
        for (file, stored) in batch {
            let (Some(hash), Some(fresh)) = (hashes.get(file), outputs.get(file)) else {
                continue;
            };
            let stale = stale_ids(stored, fresh);
            if !stale.is_empty() {
                plan.files.push(PlanFile {
                    path: file.clone(),
                    content_hash: *hash,
                    stale,
                });
            }
        }
        if (n + 1).is_multiple_of(16) {
            tracing::info!(index_id = %index.id, files_done = (n + 1) * BATCH_SIZE, files = candidates.len(), planned = plan.stale_count(), "M006: planning");
        }
    }
    report.files_planned = plan.files.len();
    report.rows_planned = plan.stale_count();
    Ok((plan, report))
}

/// Each file's fresh id set: the union over every pipeline in `pipelines`
/// (#12402).
///
/// What: `parse_files_only` (tombstone and sops handling included), then,
/// for `windowed`, `split_for_embed` over the same chunks. Every input file
/// gets an entry, so a file that parses to nothing has an empty set. A split
/// that reports no window after [`resolve_pipelines`] found one is an `Err`.
async fn current_outputs(
    indexer: &CodeIndexer,
    files: Vec<(String, String)>,
    pipelines: Pipelines,
) -> Result<HashMap<String, HashSet<String>>> {
    let mut out: HashMap<String, HashSet<String>> = files
        .iter()
        .map(|(path, _)| (path.clone(), HashSet::new()))
        .collect();
    let parsed = indexer.parse_files_only(files).await?;
    if pipelines.unsplit {
        push_ids(&mut out, &parsed.chunks);
    }
    if pipelines.windowed {
        // An empty input never splits and reports no headers either.
        let any = !parsed.chunks.is_empty();
        let (split, headers) = indexer.split_for_embed(parsed.chunks).await?;
        if any && headers.is_none() {
            anyhow::bail!("M006: the embedder window became unknown during the pass");
        }
        push_ids(&mut out, &split);
    }
    Ok(out)
}

/// Add each chunk's id to its file's set in `out`.
fn push_ids(out: &mut HashMap<String, HashSet<String>>, chunks: &[RawChunk]) {
    for chunk in chunks {
        if let Some(set) = out.get_mut(&chunk.file) {
            set.insert(chunk.id.clone());
        }
    }
}

/// The stored ids to delete, decided per row (#12402).
///
/// Why: a file-level rule ("delete only when a whole current chunking is
/// stored") kept every stale row of a file once any one current chunk was
/// unstored: a chunk-cap drop, a pre-#10481 long function, an edit not yet
/// reindexed. A per-row rule deletes a row only where a current row already
/// replaces it, so no line loses its last row.
/// What: a stored id is stale when it is not in `fresh` AND some stored id
/// that IS in `fresh`, of the same `(file, type, name)`, has a span that
/// overlaps its span. Every other stored id is kept: a fresh id, an
/// unparseable or positional id, and a stale row with no stored fresh
/// sibling.
/// Test: `stale_ids_deletes_only_rows_a_stored_current_sibling_replaces`,
/// `m006_keeps_a_stale_row_with_no_stored_current_sibling`.
pub(super) fn stale_ids(stored: &[String], fresh: &HashSet<String>) -> Vec<String> {
    let mut siblings: HashMap<(String, String, String), Vec<(usize, usize)>> = HashMap::new();
    for id in stored.iter().filter(|id| fresh.contains(id.as_str())) {
        if let Some((key, span)) = named_span(id) {
            siblings.entry(key).or_default().push(span);
        }
    }
    stored
        .iter()
        .filter(|id| !fresh.contains(id.as_str()))
        .filter(|id| {
            named_span(id).is_some_and(|(key, (start, end))| {
                siblings
                    .get(&key)
                    .is_some_and(|spans| spans.iter().any(|&(s, e)| s <= end && start <= e))
            })
        })
        .cloned()
        .collect()
}

/// `((file, type, name), (start, end))` of a named chunk id.
type NamedSpan = ((String, String, String), (usize, usize));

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
