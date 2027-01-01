//! The files a rescan's sweep judges for removal (#14284, #13905).
//!
//! Why: split from `watch_rescan`, which holds the pass itself, to keep that
//! file under the line cap.
//! What: [`stored_files`], the one listing `sweep_deleted` walks.
//! Test: `an_offline_delete_leaves_nothing_after_one_restart_or_two`.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::RwLock;

use crate::core::CodeIndexer;

/// Every file the index holds something for: tracked, chunked or hashed.
///
/// Why (#14284): the tracker is empty after a restart, and a file with no
/// chunks has only a hash row.
/// What: `hashes` is the pass's own read. A failed listing is `Err`, and the
/// caller then judges the other two sources only.
pub(crate) async fn stored_files(
    tracked: &HashSet<PathBuf>,
    hashes: &HashMap<PathBuf, String>,
    indexer: &Arc<RwLock<CodeIndexer>>,
) -> (BTreeSet<PathBuf>, anyhow::Result<()>) {
    let mut files: BTreeSet<PathBuf> = tracked.iter().chain(hashes.keys()).cloned().collect();
    let idx = indexer.read().await;
    // #13905: no store lists a refused write's file once the chunk map is evicted.
    files.extend(idx.unsaved_files().into_iter().map(PathBuf::from));
    let chunked = idx.indexed_file_set().await;
    let listed = chunked.map(|chunked| files.extend(chunked.into_iter().map(PathBuf::from)));
    (files, listed)
}
