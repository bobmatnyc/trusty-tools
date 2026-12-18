//! What the file watcher asks the OS to watch, and which watcher events the
//! consumer drops (#13721).
//!
//! Why: one recursive OS watch per index root made the OS deliver every event
//! under the root, including agent worktrees, build output and dependency
//! trees, and every filter ran after delivery. On macOS the system daemon that
//! serves those streams grew to tens of GB.
//! What: [`os_watch_list`] names the top-level children whose subtrees a
//! root's OS watch covers; [`is_excluded_top_level`] is the name test that
//! list and the root-level poll share; [`event_in_skipped_dir`] is the
//! consumer's skip test in the split (FSEvents) mode, judged relative to the
//! root; [`is_noise_path`] is the split watcher's raw-callback drop of the
//! Architect's churn files.
//! Test: `watch_list_skips_each_excluded_name_and_keeps_the_rest`,
//! `watch_list_ignores_the_roots_own_path`,
//! `skip_check_is_root_relative_and_still_skips_nested_build_dirs`,
//! `nested_worktrees_is_dropped_by_the_watcher_but_not_by_the_walker`,
//! `the_skip_test_follows_the_watch_mode`.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use crate::service::walker::path_in_skipped_dir;

/// Top-level directory names never handed to the OS watcher (#13721).
///
/// Matched on the exact name of a direct child of an index root, never on the
/// root's own path. Every name but `.worktrees` is also in the walker's
/// `SKIP_DIRS`, so a full walk indexes nothing under them.
pub(crate) const EXCLUDED_TOP_LEVEL: &[&str] = &[
    ".claude",
    ".git",
    // #13721: the index's own storage directory when it sits in the root.
    ".trusty-search",
    ".worktrees",
    ".venv",
    "__pycache__",
    "node_modules",
    "target",
];

/// The one excluded name the walker does not skip (#13721). Watcher events at
/// any depth under it are dropped; what a full walk admits is unchanged.
const WATCHER_ONLY_SKIP_DIR: &str = ".worktrees";

/// Whether `name` is one of [`EXCLUDED_TOP_LEVEL`].
pub(crate) fn is_excluded_top_level(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| EXCLUDED_TOP_LEVEL.contains(&name))
}

/// The paths a root's OS watcher watches, each recursively (#13721).
///
/// Why: the OS delivers every event under a watched path, so the only way to
/// stop delivery from an excluded subtree is to never watch it.
/// What: the direct children of `root` that are real directories (a symlink is
/// not followed), whose name is not in [`EXCLUDED_TOP_LEVEL`], and whose path
/// is valid UTF-8 (notify's FSEvents backend unwraps `to_str` on every watched
/// path). Sorted. A root that is a file has no children: it is polled only.
/// An entry that cannot be read is skipped; a root that cannot be read is an
/// error, so a missing root fails the start as it did before.
/// Test: `watch_list_skips_each_excluded_name_and_keeps_the_rest`,
/// `watch_list_ignores_the_roots_own_path`.
pub(crate) fn os_watch_list(root: &Path) -> io::Result<Vec<PathBuf>> {
    if !std::fs::metadata(root)?.is_dir() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if is_os_watchable(&path) {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// Whether `child`, a direct child of a root, belongs on the OS watch list.
///
/// What: the per-entry rule of [`os_watch_list`], shared with the re-arm that
/// runs when a top-level entry appears or disappears. A missing path is not
/// watchable.
pub(crate) fn is_os_watchable(child: &Path) -> bool {
    let is_real_dir = child.symlink_metadata().is_ok_and(|m| m.is_dir());
    is_real_dir && child.to_str().is_some() && !child.file_name().is_some_and(is_excluded_top_level)
}

/// Whether the consumer drops a watcher event for `path` in the split mode
/// (#13721); other backends keep the whole-path test (`WatchMode::skips_event`).
///
/// Why: the old check scanned every component of the ABSOLUTE event path, so
/// an index rooted under `.claude/worktrees/<id>` dropped every save.
/// What: `rel` is `path` relative to its watched root, as
/// `watch_loop::watcher_relative_path` computes it. A relative `rel` is
/// tested against the walker's skip names plus `.worktrees` at any depth; an
/// absolute `rel` (the event lies outside the root) keeps the old whole-path
/// test.
/// Test: `skip_check_is_root_relative_and_still_skips_nested_build_dirs`,
/// `nested_worktrees_is_dropped_by_the_watcher_but_not_by_the_walker`.
pub(crate) fn event_in_skipped_dir(path: &Path, rel: &Path) -> bool {
    if rel.is_absolute() {
        return path_in_skipped_dir(path);
    }
    path_in_skipped_dir(rel)
        || rel
            .components()
            .any(|c| c.as_os_str() == WATCHER_ONLY_SKIP_DIR)
}

/// Root-relative directories whose whole tree is watcher noise (#13721): the
/// Architect's cache.
const NOISE_DIRS: &[&str] = &["local/cache"];

/// Root-relative `(directory, file-name prefix)` pairs that are watcher noise
/// (#13721): the Architect's liveness file and statusline cache, plus the
/// temp and rename siblings their writers create next to them.
const NOISE_FILES: &[(&str, &str)] = &[
    ("local/meta", "sched.alive"),
    ("inbox", "statusline-usage.json"),
];

/// Whether a raw watcher event for `path` under `root` is noise the split
/// watcher drops before the debouncer (#13721).
///
/// Why: these paths are rewritten every few seconds and are never source;
/// each event they produce is fseventsd work and debounce-queue work.
/// What: judged on `path` relative to `root`, component by component, so
/// `local/cache2/` is kept when `local/cache/` is dropped. A path outside
/// `root`, and `root` itself, are never noise: a root the user configured is
/// judged from its own top, so a root at `<x>/local/cache` keeps its events.
/// Test: `architect_noise_paths_are_dropped_while_a_sibling_edit_arrives`,
/// `excluded_events_never_reach_the_raw_handler`,
/// `a_root_inside_an_excluded_prefix_keeps_its_events_and_siblings_are_kept`.
pub(crate) fn is_noise_path(root: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    if rel.as_os_str().is_empty() {
        return false;
    }
    if NOISE_DIRS.iter().any(|dir| rel.starts_with(Path::new(dir))) {
        return true;
    }
    NOISE_FILES.iter().any(|(dir, prefix)| {
        rel.parent() == Some(Path::new(dir))
            && rel
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with(prefix))
    })
}

#[cfg(test)]
#[path = "watch_scope_13721_tests.rs"]
mod tests;
