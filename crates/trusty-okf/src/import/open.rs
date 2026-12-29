//! Opens one bundle for a run of an importer that writes its own entries.
//! #14482
//!
//! Why: the sent-mail and the document writer start the same way: refuse a
//! link anywhere, take the bundle, stop at an unfinished write, begin the
//! `log.md` batch. A dry run must do the checks and leave no trace.
//! What: [`open_tree`] gives the tree as read after the bundle is open.
//! Test: `a_link_anywhere_in_the_tree_is_refused_before_any_write`,
//! `a_dry_run_counts_the_same_and_writes_nothing`.

use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset};

use crate::OkfError;
use crate::build::registry::SourceRegistry;
use crate::bundle::Bundle;
use crate::bundle::log_md::LogBatch;
use crate::bundle::paths::io_err;
use crate::bundle::record::instant_string;
use crate::bundle::tree::{SkipReason, Tree, read_tree};
use crate::state::revisions::run_id;

/// The open bundle of a run that writes.
pub(super) struct Out {
    pub bundle: Bundle,
    pub batch: LogBatch,
}

/// One bundle, read and, unless the run is dry, open for writes.
pub(super) struct Opened {
    pub root: PathBuf,
    pub tree: Tree,
    /// `None` in a dry run.
    pub out: Option<Out>,
}

/// Open the bundle in the folder `folder` of `parent` for one run named by
/// `name`, the source `source` and `now`.
///
/// # Errors
/// `PathEscape` when `parent`, the folder or anything in the tree is a link,
/// before any write; a read, lock or recovery failure.
pub(super) fn open_tree(
    parent: &Path,
    folder: &str,
    name: &str,
    source: &str,
    dry: bool,
    now: &DateTime<FixedOffset>,
) -> Result<Opened, OkfError> {
    let read = || -> Result<Tree, OkfError> {
        let tree = read_tree(parent, folder)?;
        if tree.skipped.contains_key(&SkipReason::Link) {
            return Err(OkfError::PathEscape(parent.join(folder)));
        }
        Ok(tree)
    };
    let root = parent.join(folder);
    let tree = read()?;
    // A linked `_sources` is refused here, before the lock file is made.
    SourceRegistry::load(&root)?;
    if dry {
        let out = None;
        return Ok(Opened { root, tree, out });
    }
    make_folder(&root)?;
    let bundle = Bundle::at(&root)?;
    bundle.check_recovery(&[])?;
    let root = bundle.root().to_path_buf();
    let tree = read()?;
    let run = run_id(name, &[source, &instant_string(now)]);
    let batch = LogBatch::begin(&bundle, &run)?;
    let out = Some(Out { bundle, batch });
    Ok(Opened { root, tree, out })
}

/// Create the bundle folder, readable by its owner only.
fn make_folder(root: &Path) -> Result<(), OkfError> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new().mode(0o700).create(root) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(io_err(root, e)),
        _ => Ok(()),
    }
}
