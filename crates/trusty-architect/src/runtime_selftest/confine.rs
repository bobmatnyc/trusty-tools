//! Where the canary's children may write: the directory the caller named.
//!
//! Why: the canary starts programs that write to the ledger, the dashboard
//! and four files beside them, and the environment can move most of these.
//! The caller's `--canary-root` must hold them all, or the canary does not run.
//! What: [`writers`] lists every file or store a child writes; [`named_root`]
//! refuses the run when one lies outside the root. [`Confined`] sets what is
//! not a choice of store for every child of the canary:
//! - `TMPDIR`: a scratch directory in the root, removed at the end (the
//!   apply's dry runs, the sync's lock file);
//! - `DATG_CMD`, `DASHBOARD_DB_CMD`: the commands of this run, never others;
//! - `QUESTIONS_RC_KICK=off`: a closed question starts no `questions_rc` pass
//!   (it writes `inbox/questions-rc.json` and types into tmux);
//! - `PYTHONDONTWRITEBYTECODE=1`: no `__pycache__` beside the scripts.
//!
//! Not written by a canary block, which names no task: the steering log,
//! `tasks.db` events, `task_progress.py`, ilio's `metrics.jsonl`.
//! Test: `the_canary_refuses_a_store_outside_the_named_root`,
//! `the_canary_refuses_each_side_file_outside_the_named_root`,
//! `the_canary_children_get_a_confined_environment`.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use super::Cx;
use crate::il_agent::pulse::shell_quote;
use crate::ilcron::Crash;
use crate::writers::{errno_text, os_class};

/// `path` with symlinks resolved. The part that does not exist yet is kept
/// as it is. `None` for a path with a `..` (the script takes it out before it
/// follows symlinks, the system after) and for one that does not resolve.
fn real(path: &Path) -> Option<PathBuf> {
    if path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        if let Ok(found) = at.canonicalize() {
            return Some(missing.iter().rev().fold(found, |p, c| p.join(c)));
        }
        // It exists and does not resolve: a link to nowhere, or no access.
        if at.symlink_metadata().is_ok() {
            return None;
        }
        match at.components().next_back() {
            Some(Component::Normal(c)) => missing.push(c.to_owned()),
            _ => return None,
        }
        at = at.parent()?;
    }
}

/// Why: a store inside the root may hold a symlink that leads out of it.
/// What: `path` resolves inside `root`, and so does every directory and
/// symlink below it; `seen` holds the directories already walked, so a link
/// cycle ends. A directory that cannot be read is not inside.
/// Test: `the_canary_refuses_a_store_outside_the_named_root`.
fn inside(path: &Path, root: &Path, seen: &mut HashSet<PathBuf>) -> bool {
    let Some(at) = real(path).filter(|p| p.starts_with(root)) else {
        return false;
    };
    let mut entries = match std::fs::read_dir(&at) {
        Ok(entries) => entries,
        // A file, or nothing there yet.
        Err(e) => return matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
    };
    if !seen.insert(at) {
        return true;
    }
    entries.all(|e| {
        e.and_then(|e| Ok((e.path(), e.file_type()?)))
            .is_ok_and(|(p, kind)| kind.is_file() || inside(&p, root, seen))
    })
}

/// Every store and file a child of the canary writes, with its name in the
/// refusal. A child runs in the checkout, so a relative value counts from there.
fn writers(cx: &Cx<'_>) -> Vec<(&'static str, PathBuf)> {
    let env = |k: &str| (cx.o.env)(k).filter(|v| !v.is_empty());
    let checkout = cx.o.checkout;
    let cache = checkout.join("local").join("cache");
    let mut all = vec![
        // `datg`: state.json, log.jsonl, archive.jsonl, .lock.
        ("IL store", cx.il.join(".trusty-mpm").join("datg")),
        // `dashboard-db`: the items, .lock, .id-counters.json, the change log.
        ("dashboard store", cx.dash_root.clone()),
        // `dashboard-db delete`: beside the store, not in it.
        (
            "dashboard prune log",
            cx.dash_root
                .parent()
                .unwrap_or(&cx.dash_root)
                .join("owner-queue-archive")
                .join("pruned.jsonl"),
        ),
        // `ilio._mark_applied`.
        (
            "ilio apply record",
            env("ILIO_DIR")
                .map_or_else(|| checkout.join("local").join("ilio"), |d| checkout.join(d))
                .join("last-apply.json"),
        ),
        // The sync: an overwritten hand edit, the token push, and the files
        // SQLite may make beside a database it reads.
        (
            "sync overwrite log",
            env("IL_SYNC_LOG").map_or_else(
                || cache.join("il-sync-overwrites.jsonl"),
                |f| checkout.join(f),
            ),
        ),
        ("token push state", cache.join("task-reconcile-push.json")),
        (
            "token push state",
            cache.join("task-reconcile-push.json.tmp"),
        ),
        ("tasks database", cache.join("tasks.db")),
    ];
    // `datg` obeys this variable over its project.
    if let Some(dir) = env("DATG_STATE_DIR") {
        all.push(("IL store", checkout.join(dir)));
    }
    all
}

/// Why: the canary creates and deletes live records, so the directory it may
/// write in is the caller's word, never a default.
/// What: the `--canary-root` directory, resolved, when every one of
/// [`writers`] lies [`inside`] it; else the failure line.
/// Test: `the_canary_writes_nothing_without_a_named_root`,
/// `the_canary_refuses_a_store_outside_the_named_root`,
/// `the_canary_refuses_each_side_file_outside_the_named_root`.
pub(super) fn named_root(cx: &Cx<'_>) -> Result<PathBuf, String> {
    let Some(root) = &cx.canary_root else {
        return Err("canary: not run: no --canary-root names the stores it may write".to_owned());
    };
    let Ok(root) = root.canonicalize() else {
        return Err("canary: not run: the --canary-root directory does not exist".to_owned());
    };
    let outside = writers(cx)
        .into_iter()
        .find(|(_, p)| !inside(p, &root, &mut HashSet::new()));
    match outside {
        Some((name, _)) => Err(format!(
            "canary: not run: the {name} is outside --canary-root"
        )),
        None => Ok(root),
    }
}

/// While it lives, every child gets the module doc's environment; the end
/// takes that back and removes the scratch directory.
pub(super) struct Confined<'c, 'o> {
    cx: &'c Cx<'o>,
    scratch: PathBuf,
}

impl<'c, 'o> Confined<'c, 'o> {
    /// Makes the scratch directory in `root` and sets the environment.
    pub(super) fn new(cx: &'c Cx<'o>, root: &Path) -> Result<Self, Crash> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let scratch = root.join(format!(".runtime-selftest-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&scratch).map_err(|e| {
            let text = errno_text(&e, &scratch.to_string_lossy());
            Crash::new(os_class(&e), text)
        })?;
        let command = |argv: &[String]| {
            let words: Vec<String> = argv.iter().map(|w| shell_quote(w)).collect();
            words.join(" ")
        };
        *cx.child_env.borrow_mut() = vec![
            ("TMPDIR", scratch.to_string_lossy().into_owned()),
            ("DATG_CMD", command(&cx.o.commands.datg)),
            ("DASHBOARD_DB_CMD", command(&cx.o.commands.dashboard_db)),
            ("QUESTIONS_RC_KICK", "off".to_owned()),
            ("PYTHONDONTWRITEBYTECODE", "1".to_owned()),
        ];
        Ok(Self { cx, scratch })
    }
}

impl Drop for Confined<'_, '_> {
    fn drop(&mut self) {
        self.cx.child_env.borrow_mut().clear();
        // Best effort: the children are gone, so nothing writes here any more.
        let _ = std::fs::remove_dir_all(&self.scratch);
    }
}
