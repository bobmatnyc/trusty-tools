//! Shared initial-walk and live-event admission (#7379).
use crate::core::registry::IndexHandle;
use crate::service::walker::{self, walk_source_files_with_options, WalkOptions};
use crate::service::watch_rescan::RescanGate;
use std::path::{Path, PathBuf};

/// The subtrees an index walks: its `include_paths`, or its whole primary
/// root, plus every additional root (#7434).
///
/// `include_paths` narrow WITHIN the primary root only; an additional root is
/// always walked whole. One list, so the reindex walk, live admission, the
/// rescan and pushed-write admission cannot disagree about which roots count.
///
/// #10739: an include path whose real path leaves the primary root is
/// dropped. One that cannot be resolved is `Err`: the caller cannot tell
/// which files it holds, so it must neither admit nor purge on this answer.
/// Test: `an_unresolvable_include_root_purges_nothing_and_pushes_are_undetermined`.
pub(crate) fn configured_roots(handle: &IndexHandle) -> std::io::Result<Vec<PathBuf>> {
    let mut roots = Vec::new();
    for root in checked_roots(handle) {
        match root.resolution {
            RootResolution::Outside => {}
            // #10739: an I/O error is not evidence the subtree's files left the index.
            RootResolution::Unresolved(err) if root.include => {
                return Err(std::io::Error::new(
                    err.kind(),
                    format!("include path {}: {err}", root.raw.display()),
                ));
            }
            _ => roots.push(root.raw),
        }
    }
    Ok(roots)
}

/// One configured root after the #10739 containment check.
struct CheckedRoot {
    /// The root as configured.
    raw: PathBuf,
    /// An `include_paths` entry, the only kind the check confines (#10739).
    include: bool,
    resolution: RootResolution,
}

/// Where a configured root really is (#10739).
enum RootResolution {
    /// Its real path; for an include path, one under the primary root's.
    Inside(PathBuf),
    /// An include path whose real path is outside the primary root.
    Outside,
    /// Resolution failed; an include path in this state is refused.
    Unresolved(std::io::Error),
}

/// [`configured_roots`] before the filter: each root with its real path (#10739).
///
/// Why: the containment check has to run where every consumer reads the
/// roots, or the walk, the watcher, the prune, the rescan and pushed writes
/// disagree about an include path symlinked out of the root.
/// What: the primary root (when no include path narrows it) and each
/// additional root are canonicalised and exempt. Each include path resolves
/// through [`resolve_existing_prefix`] and must land under the primary root's
/// real path; an I/O error on either side is `Unresolved`.
/// Test: `a_watcher_event_under_an_out_of_root_symlink_include_path_is_not_indexed`.
fn checked_roots(handle: &IndexHandle) -> Vec<CheckedRoot> {
    let exempt = |raw: &PathBuf| CheckedRoot {
        raw: raw.clone(),
        include: false,
        resolution: match raw.canonicalize() {
            Ok(real) => RootResolution::Inside(real),
            Err(err) => RootResolution::Unresolved(err),
        },
    };
    let mut roots = Vec::new();
    if handle.include_paths.is_empty() {
        roots.push(exempt(&handle.root_path));
    } else {
        let real_root = handle.root_path.canonicalize();
        for raw in &handle.include_paths {
            let resolution = match &real_root {
                Err(err) => RootResolution::Unresolved(std::io::Error::new(
                    err.kind(),
                    format!("index root: {err}"),
                )),
                Ok(real_root) => include_resolution(real_root, raw),
            };
            roots.push(CheckedRoot {
                raw: raw.clone(),
                include: true,
                resolution,
            });
        }
    }
    roots.extend(handle.additional_roots.iter().map(exempt));
    roots
}

/// Resolve include path `raw` against the primary root's real path (#10739).
///
/// What: `Inside(real)` when it lands under `real_root`; `Outside` or
/// `Unresolved` otherwise, each logged, since either refuses the path.
fn include_resolution(real_root: &Path, raw: &Path) -> RootResolution {
    match resolve_existing_prefix(raw) {
        Ok(real) if real.starts_with(real_root) => RootResolution::Inside(real),
        Ok(real) => {
            tracing::warn!(
                path = %raw.display(),
                real = %real.display(),
                "include path resolves outside the index root; refused"
            );
            RootResolution::Outside
        }
        Err(err) => {
            tracing::warn!(path = %raw.display(), %err, "include path could not be resolved; refused");
            RootResolution::Unresolved(err)
        }
    }
}

/// The real path of `path`, resolving its longest existing prefix (#10739).
///
/// Why: an include path that does not exist yet can still sit under a
/// symlinked parent, so a plain "missing means fine" check would admit it.
/// What: canonicalises the deepest ancestor that exists (a dangling link
/// counts as existing and fails), then appends the missing tail. A `..` or
/// root-only tail, or any I/O error other than not-found, is `Err`.
fn resolve_existing_prefix(path: &Path) -> std::io::Result<PathBuf> {
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        match cur.symlink_metadata() {
            Ok(_) => break,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let (Some(parent), Some(name)) = (cur.parent(), cur.file_name()) else {
                    return Err(err);
                };
                tail.push(name.to_owned());
                cur = parent;
            }
            Err(err) => return Err(err),
        }
    }
    let mut real = cur.canonicalize()?;
    real.extend(tail.iter().rev());
    Ok(real)
}

/// The walker options an index's hygiene knobs resolve to.
///
/// Issue #1372: `data_file_max_bytes` was already resolved to a concrete `u64`
/// on the handle, so the walker always receives a concrete cap.
pub(crate) fn walk_options(handle: &IndexHandle) -> WalkOptions {
    WalkOptions {
        include_docs: handle.include_docs,
        respect_gitignore: handle.respect_gitignore,
        follow_links: handle.follow_links,
        extra_skip_dirs: handle.extra_skip_dirs.clone(),
        data_file_max_bytes: handle.data_file_max_bytes,
        // #11655: the index's configured source and office/PDF caps.
        size_caps: handle.size_caps,
        // #12936: the index's opt-in extensions beyond `SOURCE_EXTS`.
        extra_extensions: handle.extra_extensions.clone(),
    }
}

pub(crate) fn walk(handle: &IndexHandle) -> walker::WalkResult {
    walk_roots(handle).0
}

/// Walk every root of `handle`, and name the additional roots that are absent.
///
/// Why (#7434): an index can span several trees, and a missing additional
/// root must degrade that root's coverage visibly rather than contribute
/// nothing silently. An absent PRIMARY root is not in the returned list; it
/// is in `unread_paths` (#13873).
/// What: the merged, filtered, sorted and de-duplicated walk of
/// [`configured_roots`], plus each additional root that is not a directory.
/// #13873: `unread_paths` lists every location whose stored chunks must stay:
/// the missing additional roots, the primary root when it is not a directory,
/// an include path that failed to resolve with an error other than not-found,
/// and each unreadable entry the walker met outside the index's
/// `exclude_globs`. `unreadable` counts those last two kinds only.
/// Test: `walk_covers_every_index_root`, `walk_records_a_missing_additional_root`,
/// `an_incremental_reindex_with_a_locked_include_parent_prunes_nothing`,
/// `an_incremental_zero_file_walk_ignores_an_unreadable_excluded_subdirectory`,
/// `an_unresolved_symlinked_include_path_keeps_its_files`.
pub(crate) fn walk_roots(handle: &IndexHandle) -> (walker::WalkResult, Vec<PathBuf>) {
    let missing: Vec<PathBuf> = handle
        .additional_roots
        .iter()
        .filter(|r| !r.is_dir())
        .cloned()
        .collect();
    // #13873: an absent primary root is no evidence its files were deleted.
    let mut unread = missing.clone();
    if !handle.root_path.is_dir() {
        unread.push(handle.root_path.clone());
    }
    let mut unreadable = 0usize;
    // #10739: walk the real path the containment check returned, so a link
    // swapped in after the check is not followed; refused include paths are
    // skipped (the check logged why).
    let include_paths: Vec<PathBuf> = checked_roots(handle)
        .into_iter()
        .filter(|r| !missing.contains(&r.raw))
        .filter_map(|r| match r.resolution {
            RootResolution::Inside(real) => Some(real),
            RootResolution::Unresolved(_) if !r.include => Some(r.raw),
            // #13873 (case g): a locked parent or a failing mount may hide files.
            RootResolution::Unresolved(err) if err.kind() != std::io::ErrorKind::NotFound => {
                unreadable += 1;
                // #13873: where the path points, links resolved as far as they
                // read, so a `pkg -> vendor/pkg` include keeps `vendor/pkg/`.
                unread.push(crate::service::include_target::readable_target(&r.raw));
                None
            }
            _ => None,
        })
        .collect();
    let mut walked_files: Vec<PathBuf> = Vec::new();
    let mut total_skipped_dirs = 0usize;
    let mut oversized: Vec<(PathBuf, u64)> = Vec::new();
    let (mut cloud_only, mut unsupported_ext) = (Vec::new(), 0usize);
    let walk_opts = walk_options(handle);
    for subtree in &include_paths {
        let w = walk_source_files_with_options(subtree, &walk_opts);
        walked_files.extend(w.files);
        oversized.extend(w.oversized);
        cloud_only.extend(w.cloud_only);
        unsupported_ext += w.unsupported_ext;
        total_skipped_dirs = total_skipped_dirs.saturating_add(w.skipped_dirs);
        // #13873: ruling 1, an excluded folder does not count, neither here nor
        // in the `unreadable` count the zero-file check reads.
        let kept: Vec<PathBuf> = w
            .unread_paths
            .into_iter()
            .filter(|p| !excluded_dir(handle, p))
            .collect();
        unreadable += kept.len();
        unread.extend(kept);
    }
    unread.sort();
    unread.dedup();

    walked_files.retain(|path| configured_file(handle, path));
    // #11651: a file the index's own filters exclude is not a size skip.
    oversized.retain(|(path, _)| configured_file(handle, path));
    oversized.sort();
    oversized.dedup();
    // #13170: the hydrate phase downloads only what the index would admit.
    cloud_only.retain(|(path, _)| configured_file(handle, path));
    cloud_only.sort();
    cloud_only.dedup();

    // De-duplicate when multiple `include_paths` overlap.
    walked_files.sort();
    walked_files.dedup();

    let walked = crate::service::walker::WalkResult {
        files: walked_files,
        skipped_dirs: total_skipped_dirs,
        unreadable,
        unread_paths: unread,
        oversized,
        cloud_only,
        unsupported_ext,
    };
    (walked, missing)
}

/// #13873: whether `exclude_globs` drop the directory `dir`.
///
/// What: tests `dir/` against the globs ending in `/**` only. Any other glob
/// never counts: a file glob (`*[0-9]*`, `**/*.db`) or a bare-`/` glob
/// (`**/x.db/`) can match the folder's name while its files are kept, and the
/// prune would drop them. A folder only such a glob names stays unread, which
/// fails closed.
/// Test: `a_forced_reindex_ignores_an_unreadable_excluded_subdirectory`,
/// `a_file_name_glob_does_not_exclude_a_locked_folder`,
/// `a_file_glob_does_not_exclude_a_locked_folder_of_the_same_name`,
/// `a_trailing_slash_glob_does_not_exclude_a_locked_folder`.
fn excluded_dir(handle: &IndexHandle, dir: &Path) -> bool {
    // #13873: only `/**` globs count; `x.db/` is not excluded by `**/*.db`
    // or by `**/x.db/`, whose files the glob does not match.
    let dir_globs: Vec<String> = handle
        .exclude_globs
        .iter()
        .filter(|g| g.ends_with("/**"))
        .cloned()
        .collect();
    globs_match(
        &handle.root_path,
        &handle.additional_roots,
        &dir_globs,
        dir,
        true,
    )
}

/// Does the include path `path` really resolve under the index `root` (#10739)?
///
/// Why: a lexical check passes `<root>/notes` when `notes` is a symlink to a
/// directory outside the root, and the walker follows its start path.
/// What: canonicalises both and tests containment. Any I/O error (a missing
/// path, a dangling link, a permission failure) is `Err`, which callers treat
/// as a refusal.
/// Test: `config_set_refuses_an_include_path_symlinked_outside_the_root`.
pub(crate) fn resolves_inside_root(root: &Path, path: &Path) -> std::io::Result<bool> {
    let real_root = std::fs::canonicalize(root)?;
    Ok(std::fs::canonicalize(path)?.starts_with(&real_root))
}

/// The per-index filters the walker applies after the walk: tombstones,
/// `exclude_globs`, `extensions` and `path_filter`.
pub(crate) fn configured_file(handle: &IndexHandle, path: &Path) -> bool {
    !tombstone_file(path)
        && !globs_exclude(
            &handle.root_path,
            &handle.additional_roots,
            &handle.exclude_globs,
            path,
        )
        && (handle.extensions.is_empty()
            || path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    handle
                        .extensions
                        .iter()
                        .any(|e| e.eq_ignore_ascii_case(ext))
                }))
        && (handle.path_filter.is_empty() || path_filter_admits(handle, path))
}

/// Does any of `globs` exclude the absolute `path` of an index with these roots?
///
/// Why (#10532): globs matched on the canonical absolute path hit directory
/// names ABOVE the index root, so a checkout at `~/archive/proj` or
/// `<repo>/.worktrees/feat` indexed nothing under `std-v1`. The walker already
/// strips the root before it tests skip-dirs (#1554); this does the same for
/// `exclude_globs`.
/// What: matches the path relative to the root that owns it (longest raw
/// prefix, else the canonical form of a root). A glob that starts with `/` is
/// an absolute pattern and is still matched against the absolute path, so a
/// pre-#10532 `exclude_globs` entry written that way keeps working. A path
/// under no root is matched as given.
/// Test: `an_index_root_under_an_archive_dir_still_indexes_its_source` and
/// `an_index_root_under_a_worktrees_dir_still_indexes_its_source` in
/// `service::server::profile_10532_tests`; `live_admission_observes_registry_replacement`.
pub(crate) fn globs_exclude(
    root: &Path,
    additional: &[PathBuf],
    globs: &[String],
    path: &Path,
) -> bool {
    globs_match(root, additional, globs, path, false)
}

/// [`globs_exclude`]; with `as_dir`, every matched form of `path` ends in a
/// separator (#13873), since `Path` drops a trailing one.
fn globs_match(
    root: &Path,
    additional: &[PathBuf],
    globs: &[String],
    path: &Path,
    as_dir: bool,
) -> bool {
    use crate::core::repo_config::path_matches_any_glob;
    if globs.is_empty() {
        return false;
    }
    let mark = |p: PathBuf| {
        if !as_dir || p.as_os_str().is_empty() {
            return p;
        }
        let mut s = p.into_os_string();
        s.push("/");
        PathBuf::from(s)
    };
    let owning = std::iter::once(root)
        .chain(additional.iter().map(PathBuf::as_path))
        .filter_map(|r| path.strip_prefix(r).ok().map(|rel| (r, rel)))
        .max_by_key(|(r, _)| r.components().count())
        .map(|(_, rel)| rel.to_path_buf())
        .or_else(|| crate::core::index_roots::strip_root(root, path));
    // A file path, the hot case, is not copied.
    let marked;
    let path: &Path = if as_dir {
        marked = mark(path.to_path_buf());
        &marked
    } else {
        path
    };
    let Some(rel) = owning else {
        return path_matches_any_glob(path, globs);
    };
    if path_matches_any_glob(&mark(rel), globs) {
        return true;
    }
    let absolute: Vec<String> = globs
        .iter()
        .filter(|g| g.starts_with('/'))
        .cloned()
        .collect();
    !absolute.is_empty() && path_matches_any_glob(path, &absolute)
}

/// Issue #111's `path_filter`, evaluated against the root that OWNS `path`.
///
/// Why (#7434): against the primary root alone the filter drops every
/// additional-root file, since none has the primary root as a prefix.
/// What: canonicalises the root table, picks the owning root by longest
/// match, and applies the filter relative to it; a path under no root is not
/// admitted.
/// Test: `walk_covers_every_index_root`.
fn path_filter_admits(handle: &IndexHandle, path: &Path) -> bool {
    let canonical = |r: &Path| r.canonicalize().unwrap_or_else(|_| r.to_path_buf());
    let roots = crate::core::index_roots::IndexRoots::new(
        canonical(&handle.root_path),
        handle
            .additional_roots
            .iter()
            .map(|r| canonical(r))
            .collect(),
    );
    roots.owning_root(path).is_some_and(|root| {
        crate::core::registry::path_matches_filter(path, root, &handle.path_filter)
    })
}
fn tombstone_file(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("md") || is_cloud_only(path) {
        return false;
    }
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut prefix = Vec::new();
    file.take(65 * 1024).read_to_end(&mut prefix).is_ok()
        && trusty_common::knowledge_document::is_tombstone(&String::from_utf8_lossy(&prefix))
}
/// #13137: whether `path` is a cloud-only (dataless) file; reads metadata only.
fn is_cloud_only(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| crate::core::cloud_file::is_dataless(&m))
}

#[cfg(test)]
#[path = "index_admission_cloud_13137_tests.rs"]
mod cloud_13137_tests;

/// Whether the live policy indexes a path — or whether that could not be decided.
///
/// Why (#7396): [`apply_modified`] routes a negative answer into the REMOVAL
/// path, so "the policy excludes this path" and "the filesystem could not
/// answer right now" must not share one answer. A transient `EACCES`, a
/// network-mount hiccup, or the window inside an atomic rename would otherwise
/// delete every chunk the file owns.
/// What: three states. Only [`Admission::Excluded`] may reach a removal.
/// Test: `a_transient_canonicalize_failure_keeps_chunks_and_schedules_a_rescan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    /// The current policy indexes this path.
    Included,
    /// The current policy excludes this path, or the path is definitively gone.
    Excluded,
    /// The filesystem could not answer. Nothing may be removed on this.
    Undetermined,
}

/// Classify a `canonicalize` failure as definitive absence or a transient miss.
///
/// Why (#7396): the removal branch is destructive, so it may only be taken on
/// an error that actually means "this path is gone".
/// What: a `NotFound` is re-checked with `symlink_metadata`, which neither
/// follows links nor needs the whole prefix resolved; a second `NotFound` is
/// the definitive answer. Every other error kind is undetermined.
/// Test: `a_transient_canonicalize_failure_keeps_chunks_and_schedules_a_rescan`.
fn resolve_failure(path: &Path, err: &std::io::Error) -> Admission {
    let gone = err.kind() == std::io::ErrorKind::NotFound
        && path
            .symlink_metadata()
            .err()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    if gone {
        Admission::Excluded
    } else {
        Admission::Undetermined
    }
}

/// Why: watcher saves must honor the same current policy as reindex. #8922:
/// boot reconcile, the reindex prune, the rescan sweep and `index_file` ask
/// it too, so no ingest path admits a file the walker skips.
/// What: check configured subtrees and filters, then the walker's ignore engine along only this path.
/// Test: `live_admission_observes_registry_replacement`,
/// `every_ingest_path_skips_a_file_the_walker_excludes`,
/// `every_ingest_path_refuses_a_held_index`.
pub(crate) fn admits(handle: &IndexHandle, path: &Path) -> Admission {
    // #9059: a held index admits nothing and removes nothing.
    if crate::service::exclude_hold::hold(handle).is_some() {
        return Admission::Undetermined;
    }
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(err) => return resolve_failure(path, &err),
    };
    // #13137: decided from metadata alone, before any check that opens the file.
    // Undetermined, not Excluded: the file still exists, so its chunks stay
    // (#7396: never delete on an uncertain answer).
    if is_cloud_only(&path) {
        return Admission::Undetermined;
    }
    if !configured_file(handle, &path) {
        return Admission::Excluded;
    }
    let opts = walk_options(handle);
    // #7396: a root we could not resolve is not evidence that the file left the
    // index, so it downgrades the fall-through answer rather than being skipped.
    let mut undecided = false;
    // #10739: an include path resolving outside the primary root admits nothing.
    for checked in checked_roots(handle) {
        let root = match checked.resolution {
            RootResolution::Inside(root) => root,
            RootResolution::Outside => continue,
            RootResolution::Unresolved(err) => {
                undecided |= resolve_failure(&checked.raw, &err) == Admission::Undetermined;
                continue;
            }
        };
        if !path.starts_with(&root) || !walker::path_admitted(&root, &path, &opts) {
            continue;
        }
        let target = path.clone();
        let mut builder = walker::configured_builder(&root, &opts);
        builder.filter_entry(move |entry| target.starts_with(entry.path()));
        match walk_verdict(builder.build(), &path) {
            Some(Admission::Included) => return Admission::Included,
            // #8922: a walk error along the path is not an exclusion (#7396).
            Some(_) => undecided = true,
            None => {}
        }
    }
    if undecided {
        Admission::Undetermined
    } else {
        Admission::Excluded
    }
}

/// What the targeted walk along `path` says about it.
///
/// Why (#8922): the walk used to drop its errors, so an `EACCES` or `ESTALE`
/// on a directory along the path read as "the walker skips this file" and the
/// caller purged it — the destructive answer #7396 forbids on an uncertain one.
/// What: `Included` when the walk yields `path` as a file; `Undetermined` when
/// it did not but some entry errored; `None` when it finished cleanly without
/// the file, which is a genuine exclusion.
/// Test: `a_walk_error_along_the_path_is_undetermined_not_excluded`.
fn walk_verdict(
    entries: impl IntoIterator<Item = Result<ignore::DirEntry, ignore::Error>>,
    path: &Path,
) -> Option<Admission> {
    let mut errored = false;
    for entry in entries {
        match entry {
            Ok(e) if e.path() == path && e.file_type().is_some_and(|t| t.is_file()) => {
                return Some(Admission::Included);
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(path = %path.display(), %err, "admission walk error");
                errored = true;
            }
        }
    }
    errored.then_some(Admission::Undetermined)
}

/// Leave the index untouched and ask a rescan to settle this path.
///
/// Why (#7396): the alternative at an undecidable admission is to guess, and
/// the wrong guess deletes data. A rescan re-derives the path's state from
/// disk, which is the recovery the dropped-event path already uses.
/// What: warns with the reason, then asks [`RescanGate::request`] for a pass.
/// The gate, not this function, decides whether a timer is armed: one cause —
/// a mount that went away, a directory the daemon lost access to — answers
/// every event in a batch undecidably, and one full-tree reconcile settles all
/// of them, so a request made while one is already outstanding is dropped
/// (#7396). Consecutive-failure backoff belongs to the rescan arm, which owns
/// that counter; a deferred save is a fresh request.
/// Test: `a_transient_canonicalize_failure_keeps_chunks_and_schedules_a_rescan`,
/// `three_undecidable_events_schedule_exactly_one_rescan`.
pub(crate) fn defer_to_rescan(
    index_id: &crate::core::registry::IndexId,
    path: &Path,
    reason: &str,
    rescan: Option<&RescanGate>,
) {
    let armed = rescan.is_some_and(RescanGate::request);
    tracing::warn!(
        index_id = %index_id,
        path = %path.display(),
        reason,
        armed,
        "live admission could not be decided — index left untouched, deferring to a rescan",
    );
}

/// Settle a watcher edit whose file could not be read.
///
/// Why (#13137): a read that timed out (a stalled cloud folder, or every read
/// slot held) can succeed later, so dropping it loses the edit; a read that
/// can never succeed (bad encoding, a corrupt document, no permission) must
/// not arm a rescan on every save.
/// What: `Transient` defers to a rescan; `Permanent` warns and skips the edit.
/// Test: `edit_whose_read_times_out_is_deferred_to_rescan_not_dropped`,
/// `non_utf8_save_does_not_arm_a_rescan`.
pub(crate) fn settle_read_failure(
    index_id: &crate::core::registry::IndexId,
    path: &Path,
    failure: crate::core::extract::ReadFailure,
    rescan: Option<&RescanGate>,
) {
    use crate::core::extract::ReadFailure;
    match failure {
        ReadFailure::Transient(err) => {
            defer_to_rescan(
                index_id,
                path,
                &format!("file could not be read: {err}"),
                rescan,
            );
        }
        ReadFailure::Permanent(err) => {
            tracing::warn!(index_id = %index_id, %err, ?path, "skip unreadable file");
        }
    }
}

/// Settle a watched save that did not land.
///
/// Why (#13905): a write redb refused kept no hash, so a rescan resends the
/// file; without one the file stays out of redb until the next edit.
/// What: a read failure goes to [`settle_read_failure`]; a refused write
/// defers to a rescan through the same gate.
/// Test: `a_watched_save_redb_refused_is_retried_by_a_rescan`,
/// `edit_whose_read_times_out_is_deferred_to_rescan_not_dropped`.
pub(crate) fn settle_modified_failure(
    index_id: &crate::core::registry::IndexId,
    path: &Path,
    failure: crate::service::watch_loop::ModifiedFailure,
    rescan: Option<&RescanGate>,
) {
    use crate::service::watch_loop::ModifiedFailure;
    match failure {
        ModifiedFailure::Read(err) => settle_read_failure(index_id, path, err, rescan),
        ModifiedFailure::WriteRefused => {
            defer_to_rescan(index_id, path, "the redb corpus write was refused", rescan);
        }
    }
}

/// Read live policy for each delivered modification, including updates after watcher startup.
///
/// Why (#7396): an undecidable admission must not reach `handle_removed`.
/// What: the three [`Admission`] states map to index, remove, and defer; only
/// the third leaves the index untouched and re-arms a rescan. #7434: `watched`
/// carries the watch's root slot, so an event under an additional root is
/// keyed `@root<n>/…`, the encoding the reindex walk uses.
/// Test: `a_transient_canonicalize_failure_keeps_chunks_and_schedules_a_rescan`,
/// `live_admission_observes_registry_replacement`,
/// `three_undecidable_events_schedule_exactly_one_rescan`.
pub(crate) async fn apply_modified(
    registry: &crate::core::registry::IndexRegistry,
    index_id: &crate::core::registry::IndexId,
    path: &Path,
    watched: &crate::service::watch_roots::WatchedRoot,
    indexer: &std::sync::Arc<tokio::sync::RwLock<crate::core::CodeIndexer>>,
    indexed_files: &crate::service::IndexedFiles,
    rescan: Option<&RescanGate>,
) {
    let Some(handle) = registry.get(index_id) else {
        // #7396: an absent handle is a failed pass, not a reason to drop the
        // event — the ruling `watch_rescan::reconcile_registered` already makes.
        defer_to_rescan(index_id, path, "index is not registered", rescan);
        return;
    };
    match admits(&handle, path) {
        Admission::Included => {
            if let Some(err) = crate::service::watch_loop::handle_modified_in_root(
                path,
                index_id,
                watched,
                indexer,
                indexed_files,
                handle.size_caps,
            )
            .await
            {
                settle_modified_failure(index_id, path, err, rescan);
            }
        }
        Admission::Excluded => {
            crate::service::watch_loop::handle_removed_in_root(
                path,
                index_id,
                watched,
                indexer,
                indexed_files,
            )
            .await;
        }
        Admission::Undetermined => {
            // #9059: name the hold, not a resolution failure, when that is why.
            let reason = match crate::service::exclude_hold::hold(&handle) {
                Some(h) => h.reason(),
                // #13137: an evicted file keeps its chunks until it is local again.
                None if is_cloud_only(path) => "file is cloud-only (not downloaded)".to_string(),
                None => "path could not be resolved".to_string(),
            };
            defer_to_rescan(index_id, path, &reason, rescan);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        registry::{IndexId, IndexRegistry},
        CodeIndexer,
    };
    use crate::service::watcher::WatchEvent;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::RwLock;
    #[tokio::test]
    async fn live_admission_observes_registry_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("notes")).unwrap();
        for (path, content) in [
            ("notes/maya.md", "# Maya\nMaya leads Atlas."),
            ("registry.toml", "name='synthetic'"),
            ("notes/private.md", "# Private\nSynthetic excluded content"),
            ("control.md", "# Control\nOutside selected subtree"),
        ] {
            std::fs::write(root.join(path), content).unwrap();
        }
        let id = IndexId::new("synthetic");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("synthetic", &root)));
        let registry = IndexRegistry::new();
        let make = |extensions: Vec<String>, excludes: Vec<String>| {
            let mut handle = IndexHandle::bare(id.clone(), indexer.clone(), root.clone());
            handle.include_paths = vec![root.join("notes")];
            handle.extensions = extensions;
            handle.exclude_globs = excludes;
            handle
        };
        let handle = registry.register(make(vec!["md".into()], vec!["**/private.md".into()]));
        let expected = vec![root.join("notes/maya.md")];
        assert_eq!(walk(&handle).files, expected);
        let files = crate::service::IndexedFiles::new();
        let roots = crate::service::watch_roots::WatchedRoot::from_pair(&root, &root);
        for path in [
            "notes/maya.md",
            "notes/private.md",
            "registry.toml",
            "control.md",
        ] {
            apply_modified(
                &registry,
                &id,
                &root.join(path),
                &roots,
                &indexer,
                &files,
                None,
            )
            .await;
        }
        assert!(!indexer
            .read()
            .await
            .chunk_ids_for_file("notes/maya.md")
            .await
            .is_empty());
        for path in ["notes/private.md", "registry.toml", "control.md"] {
            assert!(indexer
                .read()
                .await
                .chunk_ids_for_file(path)
                .await
                .is_empty());
        }
        registry.register(make(vec!["rs".into()], vec![]));
        apply_modified(
            &registry,
            &id,
            &root.join("notes/maya.md"),
            &roots,
            &indexer,
            &files,
            None,
        )
        .await;
        assert!(indexer
            .read()
            .await
            .chunk_ids_for_file("notes/maya.md")
            .await
            .is_empty());
        let handle = registry.register(make(vec!["md".into()], vec![]));
        crate::service::watch_rescan::reconcile_with_policy(
            &id,
            std::slice::from_ref(&roots),
            &indexer,
            &files,
            Some(&handle),
        )
        .await
        .unwrap();
        assert!(indexer
            .read()
            .await
            .chunk_ids_for_file("registry.toml")
            .await
            .is_empty());
        assert!(indexer
            .read()
            .await
            .chunk_ids_for_file("control.md")
            .await
            .is_empty());
        assert!(!indexer
            .read()
            .await
            .chunk_ids_for_file("notes/private.md")
            .await
            .is_empty());
        let deleted = "---\nsource_id: synthetic\nsource_status: deleted\n---\nMaya leads Atlas.";
        std::fs::write(root.join("notes/maya.md"), deleted).unwrap();
        apply_modified(
            &registry,
            &id,
            &root.join("notes/maya.md"),
            &roots,
            &indexer,
            &files,
            None,
        )
        .await;
        assert!(indexer
            .read()
            .await
            .chunk_ids_for_file("notes/maya.md")
            .await
            .is_empty());
        assert!(!walk(&handle).files.contains(&root.join("notes/maya.md")));
        indexer
            .read()
            .await
            .index_file("notes/maya.md", deleted)
            .await
            .unwrap();
        assert!(indexer
            .read()
            .await
            .chunk_ids_for_file("notes/maya.md")
            .await
            .is_empty());
        crate::service::watch_rescan::reconcile_with_policy(
            &id,
            std::slice::from_ref(&roots),
            &indexer,
            &files,
            Some(&handle),
        )
        .await
        .unwrap();
        assert!(indexer
            .read()
            .await
            .chunk_ids_for_file("notes/maya.md")
            .await
            .is_empty());
    }

    /// #10273: single-file admission agrees with the walker on hidden paths —
    /// a hidden source dir is admitted, a gitignored hidden file is not.
    /// Fails against `standard_filters` called after `hidden(false)`.
    #[test]
    fn admission_admits_a_hidden_dir_file_the_walker_yields() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for rel in [".github/workflows/ci.yml", ".private/notes.yml"] {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "on: push\n").unwrap();
        }
        std::fs::write(root.join(".gitignore"), ".private/\n").unwrap();
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("hidden", &root)));
        let handle = IndexHandle::bare(IndexId::new("hidden"), indexer, root.clone());
        let ci = root.join(".github/workflows/ci.yml");
        assert_eq!(walk(&handle).files, vec![ci.clone()]);
        assert_eq!(admits(&handle, &ci), Admission::Included);
        assert_eq!(
            admits(&handle, &root.join(".private/notes.yml")),
            Admission::Excluded
        );
    }

    /// #10273: single-file admission refuses ungitignored credential files
    /// that the walker also skips; hidden CI config is still admitted.
    /// Fails against b8103ecdc2, which admitted every credential file.
    #[test]
    fn admission_refuses_credential_paths() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let creds = [
            ".ssh/config.json",
            ".aws/credentials.toml",
            ".kube/config.yml",
            ".config/gh/hosts.yml",
            ".streamlit/secrets.toml",
            ".streamlit/prod/secrets.toml",
            ".x/a/b/credentials.yaml",
        ];
        for rel in creds.iter().chain([".github/workflows/ci.yml"].iter()) {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "k = 1\n").unwrap();
        }
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("creds", &root)));
        let handle = IndexHandle::bare(IndexId::new("creds"), indexer, root.clone());
        let ci = root.join(".github/workflows/ci.yml");
        assert_eq!(walk(&handle).files, vec![ci.clone()]);
        assert_eq!(admits(&handle, &ci), Admission::Included);
        for rel in creds {
            assert_eq!(
                admits(&handle, &root.join(rel)),
                Admission::Excluded,
                "{rel}"
            );
        }
    }

    /// #8922: a walk error along the path answers `Undetermined`, never
    /// `Excluded`; a clean walk that misses the file is still an exclusion.
    /// Fails with `walk_verdict` dropping errors as `filter_map(Result::ok)` did.
    #[test]
    fn a_walk_error_along_the_path_is_undetermined_not_excluded() {
        let path = Path::new("/repo/src/lib.rs");
        let denied = ignore::Error::Io(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(
            walk_verdict(vec![Err(denied)], path),
            Some(Admission::Undetermined)
        );
        assert_eq!(walk_verdict(Vec::new(), path), None);
    }

    /// Why (#7396): `apply_modified` used to route EVERY negative answer from
    /// `admits` into `handle_removed`, and `admits` answered negative when
    /// `canonicalize` merely failed. One `EACCES`, one network-mount hiccup, or
    /// one save landing inside an atomic-rename window therefore purged the
    /// file from the index — a destructive fail-open on an uncertain answer.
    ///
    /// The fixture is a self-referential symlink at the indexed path: the path
    /// still exists (`symlink_metadata` succeeds) but `canonicalize` fails with
    /// `ELOOP`. That is deterministic on every platform and, unlike a
    /// `chmod 000` fixture, does not depend on the test user not being root —
    /// the same reasoning as `watch_rescan_tests::write_unreadable_source`.
    /// The permission and rename-window error kinds are then classified
    /// directly, since they cannot be provoked portably.
    ///
    /// Against `557ab9c5c` the chunk assertion below fails: the chunks are gone.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_transient_canonicalize_failure_keeps_chunks_and_schedules_a_rescan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("notes")).unwrap();
        let target = root.join("notes/maya.md");
        std::fs::write(&target, "# Maya\nMaya leads Atlas.").unwrap();

        let id = IndexId::new("synthetic");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("synthetic", &root)));
        let registry = IndexRegistry::new();
        let mut handle = IndexHandle::bare(id.clone(), indexer.clone(), root.clone());
        handle.include_paths = vec![root.join("notes")];
        handle.extensions = vec!["md".into()];
        registry.register(handle);
        let files = crate::service::IndexedFiles::new();
        let roots = crate::service::watch_roots::WatchedRoot::from_pair(&root, &root);

        apply_modified(&registry, &id, &target, &roots, &indexer, &files, None).await;
        assert!(
            !indexer
                .read()
                .await
                .chunk_ids_for_file("notes/maya.md")
                .await
                .is_empty(),
            "the file must be indexed before the failure is introduced"
        );

        // The path exists, but resolving it fails — the shape of a save caught
        // mid-rename, or of a mount that answered with an error this instant.
        std::fs::remove_file(&target).unwrap();
        std::os::unix::fs::symlink("maya.md", &target).unwrap();
        assert!(
            target.canonicalize().is_err(),
            "the fixture must actually break canonicalize"
        );
        assert!(
            target.symlink_metadata().is_ok(),
            "the path itself is still there — this is not a deletion"
        );
        assert_eq!(
            admits(&registry.get(&id).unwrap(), &target),
            Admission::Undetermined,
            "an unresolvable path is not an exclusion"
        );

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
        let gate = RescanGate::new(tx);
        apply_modified(
            &registry,
            &id,
            &target,
            &roots,
            &indexer,
            &files,
            Some(&gate),
        )
        .await;
        assert!(
            !indexer
                .read()
                .await
                .chunk_ids_for_file("notes/maya.md")
                .await
                .is_empty(),
            "a canonicalize failure must never delete the file's chunks"
        );
        assert_eq!(
            rx.recv().await,
            Some(WatchEvent::Rescan),
            "the undecided path must be re-armed for a rescan, not dropped"
        );

        // Error kinds that cannot be provoked portably, classified directly.
        use std::io::{Error, ErrorKind};
        assert_eq!(
            resolve_failure(&target, &Error::from(ErrorKind::PermissionDenied)),
            Admission::Undetermined,
            "a permission error is not evidence the file left the index"
        );
        assert_eq!(
            resolve_failure(&target, &Error::from(ErrorKind::NotFound)),
            Admission::Undetermined,
            "a NotFound whose path is still on disk is the rename window"
        );
        assert_eq!(
            resolve_failure(
                &root.join("notes/gone.md"),
                &Error::from(ErrorKind::NotFound)
            ),
            Admission::Excluded,
            "a path that is definitively absent still takes the removal branch"
        );
    }

    /// Why (#7396): `defer_to_rescan` armed a timer once per undecidable event,
    /// outside the `RescanFollowUp` decision that owns scheduling. The causes
    /// are not per-file — a mount that answered with an error, a directory the
    /// daemon lost access to — so one batch answers undecidably for every file
    /// under it, and the watch task paid N detached timers and N full-tree
    /// reconciles for one cause that a single pass settles.
    ///
    /// The fixture is three self-referential symlinks, the same deterministic
    /// `ELOOP` shape `a_transient_canonicalize_failure_keeps_chunks_and_
    /// schedules_a_rescan` uses, standing in for three files under one broken
    /// subtree.
    ///
    /// Against `3c7dbeaec` this fails at the count: three `Rescan` events are
    /// waiting instead of one.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn three_undecidable_events_schedule_exactly_one_rescan() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("notes")).unwrap();

        let id = IndexId::new("synthetic");
        let indexer = Arc::new(RwLock::new(CodeIndexer::new("synthetic", &root)));
        let registry = IndexRegistry::new();
        let mut handle = IndexHandle::bare(id.clone(), indexer.clone(), root.clone());
        handle.include_paths = vec![root.join("notes")];
        handle.extensions = vec!["md".into()];
        registry.register(handle);
        let files = crate::service::IndexedFiles::new();
        let roots = crate::service::watch_roots::WatchedRoot::from_pair(&root, &root);

        let targets: Vec<PathBuf> = ["maya.md", "atlas.md", "orion.md"]
            .iter()
            .map(|name| {
                let target = root.join("notes").join(name);
                std::os::unix::fs::symlink(name, &target).unwrap();
                assert_eq!(
                    admits(&registry.get(&id).unwrap(), &target),
                    Admission::Undetermined,
                    "the fixture must actually produce an undecidable admission"
                );
                target
            })
            .collect();

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
        let gate = RescanGate::new(tx);
        for target in &targets {
            apply_modified(
                &registry,
                &id,
                target,
                &roots,
                &indexer,
                &files,
                Some(&gate),
            )
            .await;
        }

        // Sleeping past the base backoff on a paused clock auto-advances to each
        // armed timer in turn and lets its detached task send, so draining after
        // it sees every `Rescan` that was armed — not just the first, which is
        // what makes the count able to fail.
        tokio::time::sleep(Duration::from_secs(60)).await;
        let mut rescans = 0usize;
        while let Ok(event) = rx.try_recv() {
            assert_eq!(event, WatchEvent::Rescan, "the gate arms nothing else");
            rescans += 1;
        }
        assert_eq!(
            rescans, 1,
            "three undecidable events must coalesce into one full-tree reconcile"
        );

        // The pass that discharges the request re-opens the gate: a later
        // undecidable event is a new cause, not a duplicate of the settled one.
        gate.disarm();
        apply_modified(
            &registry,
            &id,
            &targets[0],
            &roots,
            &indexer,
            &files,
            Some(&gate),
        )
        .await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(
            rx.try_recv().ok(),
            Some(WatchEvent::Rescan),
            "a defer after the pass must arm again"
        );
    }
}
