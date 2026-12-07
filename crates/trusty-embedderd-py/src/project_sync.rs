//! Keep the materialized sidecar `project/` equal to the Python sources
//! embedded in this binary (#12923).
//!
//! Why: the venv directory is keyed by the `uv.lock` hash alone, and
//! `project/` used to be written only by the venv build. A binary whose
//! sidecar sources changed but whose lock did not kept running the sources of
//! whichever binary first built the venv (the #12387 clamp never reached an
//! upgraded install).
//!
//! What: [`ensure_project_current`] compares every embedded runtime file with
//! its on-disk copy. On any difference it takes the bootstrap flock and
//! [`replace_project_locked`] writes a complete fresh tree to a staging
//! directory, then swaps it in with two renames. A starting sidecar therefore
//! sees either the old tree or the new tree (or, inside the swap, no tree and
//! a failed start the supervisor retries), never a mix. A running sidecar has
//! already imported every package module, so the swap does not reach it. The
//! venv itself is never touched.
//!
//! Test: `ensure_venv_refreshes_a_stale_project_without_rebuilding_the_venv`,
//! `ensure_venv_eager_refreshes_a_stale_project_without_rebuilding_the_venv`,
//! `ensure_venv_errors_when_the_project_swap_cannot_write`,
//! `ensure_venv_errors_when_the_refresh_lock_cannot_be_taken`,
//! `materialize_project_writes_package_and_lock_skips_tests`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use fs4::FileExt;
use include_dir::Dir;

use super::{acquire_bootstrap_lock, VenvLayout, PY_PROJECT};

/// A failed write or check of the materialized project (#12923).
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProjectSyncError {
    /// A filesystem step of the materialize or swap failed.
    #[error("py-embedder project: {op} {}", path.display())]
    Io {
        op: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The swap completed but the tree still differs from the embedded one.
    #[error(
        "py-embedder project {} still differs from the embedded sources after a refresh",
        .0.display()
    )]
    StillStale(PathBuf),
}

fn io_err(op: &'static str, path: &Path) -> impl FnOnce(io::Error) -> ProjectSyncError {
    let path = path.to_path_buf();
    move |source| ProjectSyncError::Io { op, path, source }
}

/// The `tests/` fixture dir is not part of the runtime project.
fn is_runtime_dir(dir: &Dir<'_>) -> bool {
    dir.path().file_name().is_none_or(|n| n != "tests")
}

/// Materialize the embedded Python project to `dest`, overwriting in place.
/// Skips `tests/` (not needed at runtime; carries a large fixture).
pub(super) fn materialize_project(dest: &Path) -> Result<(), ProjectSyncError> {
    fs::create_dir_all(dest).map_err(io_err("create", dest))?;
    write_dir(&PY_PROJECT, dest)
}

fn write_dir(dir: &Dir<'_>, root: &Path) -> Result<(), ProjectSyncError> {
    for file in dir.files() {
        let out = root.join(file.path());
        fs::write(&out, file.contents()).map_err(io_err("write", &out))?;
    }
    for sub in dir.dirs().filter(|d| is_runtime_dir(d)) {
        let out = root.join(sub.path());
        fs::create_dir_all(&out).map_err(io_err("create", &out))?;
        write_dir(sub, root)?;
    }
    Ok(())
}

/// Does every embedded runtime file exist under `dest` with identical bytes?
///
/// "Current" compares embedded files only: a file on disk that is not
/// embedded is not compared, and is purged only when a swap happens.
///
/// A missing file or a non-directory where a directory belongs is `false` (a
/// refresh repairs it); any other read error is returned, so an unreadable
/// tree is never taken as current.
fn project_is_current(dest: &Path) -> Result<bool, ProjectSyncError> {
    dir_is_current(&PY_PROJECT, dest)
}

fn dir_is_current(dir: &Dir<'_>, root: &Path) -> Result<bool, ProjectSyncError> {
    for file in dir.files() {
        let path = root.join(file.path());
        match fs::read(&path) {
            Ok(bytes) if bytes == file.contents() => {}
            Ok(_) => return Ok(false),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::IsADirectory
                ) =>
            {
                return Ok(false)
            }
            Err(e) => return Err(io_err("read", &path)(e)),
        }
    }
    for sub in dir.dirs().filter(|d| is_runtime_dir(d)) {
        if !dir_is_current(sub, root)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Make `layout.project_dir` equal the embedded sources; the venv is untouched.
///
/// Why (#12923): the `.ready` fast path returned without looking at
/// `project/`, so source changes under an unchanged `uv.lock` never reached
/// an install.
/// What: an unlocked compare first (the common case costs a few file reads
/// and no lock); on a difference, takes the bootstrap flock and calls
/// [`replace_project_locked`]. Every failure is returned: the caller must not
/// treat the layout as ready.
/// Test: `ensure_venv_refreshes_a_stale_project_without_rebuilding_the_venv`,
/// `ensure_venv_errors_when_the_project_swap_cannot_write`,
/// `ensure_venv_errors_when_the_refresh_lock_cannot_be_taken`.
pub(super) fn ensure_project_current(layout: &VenvLayout) -> anyhow::Result<()> {
    if project_is_current(&layout.project_dir)? {
        return Ok(());
    }
    tracing::warn!(
        project = %layout.project_dir.display(),
        "py-embedder: sidecar sources differ from this binary's — refreshing (#12923)"
    );
    let lock = acquire_bootstrap_lock(layout)?;
    let result = replace_project_locked(layout);
    let _ = FileExt::unlock(&lock);
    Ok(result?)
}

/// Swap a freshly written project tree into place. The caller holds the
/// bootstrap flock, so no other refresh or build runs concurrently.
///
/// What: re-checks first (a concurrent process may have refreshed while this
/// one waited for the lock); writes the full tree to `.project.staging`;
/// renames the old `project/` to `.project.retired`; renames staging to
/// `project/`; removes the retired tree; verifies the result.
/// Test: `ensure_venv_refreshes_a_stale_project_without_rebuilding_the_venv`.
pub(super) fn replace_project_locked(layout: &VenvLayout) -> Result<(), ProjectSyncError> {
    let project = &layout.project_dir;
    if project_is_current(project)? {
        return Ok(());
    }
    let staging = layout.base.join(".project.staging");
    let retired = layout.base.join(".project.retired");
    // Leftovers of an interrupted refresh; the flock makes them ours.
    remove_if_present(&staging)?;
    remove_if_present(&retired)?;
    materialize_project(&staging)?;
    match fs::rename(project, &retired) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err("move aside", project)(e)),
    }
    fs::rename(&staging, project).map_err(io_err("install", project))?;
    // Cleanup only: the next refresh removes a leftover before it starts.
    if let Err(e) = remove_if_present(&retired) {
        tracing::warn!("py-embedder: could not remove the retired project tree: {e:#}");
    }
    if !project_is_current(project)? {
        return Err(ProjectSyncError::StillStale(project.clone()));
    }
    tracing::info!(project = %project.display(), "py-embedder: sidecar sources refreshed");
    Ok(())
}

/// Remove `path` (a directory tree, file or symlink) if it exists.
fn remove_if_present(path: &Path) -> Result<(), ProjectSyncError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err("stat", path)(e)),
    };
    let removed = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    removed.map_err(io_err("remove", path))
}
