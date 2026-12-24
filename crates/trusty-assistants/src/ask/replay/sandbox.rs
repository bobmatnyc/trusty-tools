//! The per-replay sandbox copy of an assistant home (#14169).
//!
//! Why: the engine reads and writes its home; a replay must not change the
//! real one, and its copy must stay inside the home rather than in `/tmp` or
//! any shared path.
//! What: [`Sandbox::create`] makes `<home>/.replay-<uuid>/` with the home's
//! permissions, copies the home into `<that>/<id>/` keeping each entry's
//! permissions, writes the turns before the replayed one as its turn log,
//! and an empty `servers.toml` beside it. The home's `stores/` (time-varying
//! state and the real turn log), `okg/` and `attachments/` (read only through
//! tools, which a replay refuses), any other replay's sandbox and every
//! symlink are not copied. [`Sandbox::remove`] deletes the whole sandbox;
//! dropping an unremoved one deletes it too.
//! Test: `super::super::tests::replay_tests::a_replay_leaves_the_home_unchanged_and_removes_its_sandbox`.

use std::fs;
use std::path::{Path, PathBuf};

use super::ReplayError;
use crate::ask::turn_log::{TurnLog, TurnRecord};
use crate::assistants::AssistantHome;

/// Name prefix of a sandbox directory inside a home.
pub(crate) const SANDBOX_PREFIX: &str = ".replay-";

/// One replay's sandbox; removed on [`Sandbox::remove`] or drop.
pub(super) struct Sandbox {
    root: PathBuf,
    home: AssistantHome,
    removed: bool,
}

impl Sandbox {
    /// A sandbox copy of `home` whose turn log holds `prior`.
    pub(super) fn create(home: &AssistantHome, prior: &[TurnRecord]) -> Result<Self, ReplayError> {
        let perms = fs::metadata(home.path())
            .map_err(failed(home.path()))?
            .permissions();
        let root = home
            .path()
            .join(format!("{SANDBOX_PREFIX}{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).map_err(failed(&root))?;
        // #14169: from here on, any error drops the guard, which deletes it.
        let sandbox = Self {
            home: AssistantHome::under(&root, home.id().clone()),
            root,
            removed: false,
        };
        fs::set_permissions(&sandbox.root, perms).map_err(failed(&sandbox.root))?;
        copy_tree(home, home.path(), sandbox.home.path())?;
        let stores = home.stores_dir();
        if let Ok(meta) = fs::metadata(&stores) {
            let to = sandbox.home.stores_dir();
            fs::create_dir(&to).map_err(failed(&to))?;
            fs::set_permissions(&to, meta.permissions()).map_err(failed(&to))?;
        }
        let log = TurnLog::for_home(&sandbox.home);
        for turn in prior {
            log.append(turn).map_err(ReplayError::SandboxLog)?;
        }
        let servers = sandbox.servers_toml();
        fs::write(&servers, "").map_err(failed(&servers))?;
        Ok(sandbox)
    }

    /// The sandbox home the engine runs in.
    pub(super) fn home(&self) -> &AssistantHome {
        &self.home
    }

    /// The empty MCP server list the engine loads.
    pub(super) fn servers_toml(&self) -> PathBuf {
        self.root.join("servers.toml")
    }

    /// Delete the whole sandbox.
    pub(super) fn remove(mut self) -> Result<(), ReplayError> {
        self.removed = true;
        fs::remove_dir_all(&self.root).map_err(failed(&self.root))
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        if let Err(e) = fs::remove_dir_all(&self.root) {
            tracing::warn!(path = %self.root.display(), error = %e, "replay: sandbox not removed");
        }
    }
}

/// Copy directory `from` to new directory `to`, keeping permissions. At the
/// home's top level, the entries [`skipped`] names are left out.
fn copy_tree(home: &AssistantHome, from: &Path, to: &Path) -> Result<(), ReplayError> {
    let perms = fs::metadata(from).map_err(failed(from))?.permissions();
    fs::create_dir(to).map_err(failed(to))?;
    fs::set_permissions(to, perms).map_err(failed(to))?;
    for entry in fs::read_dir(from).map_err(failed(from))? {
        let entry = entry.map_err(failed(from))?;
        let path = entry.path();
        if skipped(home, &path) {
            continue;
        }
        let kind = entry.file_type().map_err(failed(&path))?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(home, &path, &target)?;
        } else if kind.is_file() {
            // `fs::copy` carries the permission bits over.
            fs::copy(&path, &target).map_err(failed(&path))?;
        }
    }
    Ok(())
}

/// Whether `path` is a top-level home entry a sandbox does not copy.
fn skipped(home: &AssistantHome, path: &Path) -> bool {
    if path.parent() != Some(home.path()) {
        return false;
    }
    let sandbox = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(SANDBOX_PREFIX));
    sandbox
        || [home.stores_dir(), home.okg_dir(), home.attachments_dir()]
            .iter()
            .any(|p| p == path)
}

/// Map an I/O error at `path` to [`ReplayError::Sandbox`].
fn failed(path: &Path) -> impl FnOnce(std::io::Error) -> ReplayError + '_ {
    move |source| ReplayError::Sandbox {
        path: path.to_path_buf(),
        source,
    }
}
