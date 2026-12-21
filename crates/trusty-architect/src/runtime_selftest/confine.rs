//! Where the canary writes: a checkout-shaped tree under `--canary-root`.
//!
//! Why: the canary creates and deletes ledger and dashboard records. In the
//! live stores they would be real ones, so it never writes there (#13850).
//! What: [`under`] is the canary's context: the stores a checkout keeps in
//! `local/` (the ledger, the dashboard store, `tasks.db` and the files beside
//! them), with the root in place of the checkout. [`named_root`] refuses a
//! root that overlaps a live store ([`live`]) or holds a symlink that leads
//! out of it. [`Confined`] sets, for every child of the canary:
//! - `TMPDIR`: a scratch directory in the root, removed at the end (the
//!   apply's dry runs, the sync's lock file);
//! - `DATG_STATE_DIR`, `ILIO_DIR`, `IL_SYNC_LOG`: the root's, over any the
//!   caller set, so no child writes the live ledger, apply record or log;
//! - `DATG_CMD`, `DASHBOARD_DB_CMD`: the commands of this run, never others;
//! - `QUESTIONS_RC_KICK=off`: a closed question starts no `questions_rc` pass
//!   (it writes `inbox/questions-rc.json` and types into tmux);
//! - `PYTHONDONTWRITEBYTECODE=1`: no `__pycache__` beside the scripts.
//!
//! The root needs a ledger with the goal `<prefix>G01` before the first run
//! (README, "Runtime selftest"). Not written by a canary block, which names
//! no task: the steering log, `tasks.db` events, `task_progress.py`, ilio's
//! `metrics.jsonl`.
//! Test: `the_canary_runs_inside_its_root_and_leaves_the_live_stores_alone`,
//! `the_canary_refuses_a_root_that_overlaps_a_live_store`,
//! `the_canary_refuses_a_store_outside_the_named_root`,
//! `the_canary_refuses_each_side_file_outside_the_named_root`,
//! `the_canary_children_get_a_confined_environment`.

use std::cell::RefCell;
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

/// #13850: the canary's context: `cx` with the stores of a checkout at
/// `root`. What the canary's apply prints goes to its own buffers.
/// Test: `the_canary_runs_inside_its_root_and_leaves_the_live_stores_alone`.
pub(super) fn under<'o>(cx: &Cx<'o>, root: &Path) -> Cx<'o> {
    let local = root.join("local");
    Cx {
        o: cx.o,
        now: cx.now,
        inbox: cx.inbox.clone(),
        il: local.join("il"),
        dash_root: local.join("owner-queue"),
        tasks_db: local.join("cache").join("tasks.db"),
        canary_root: Some(root.to_path_buf()),
        child_env: RefCell::new(Vec::new()),
        out: RefCell::new(String::new()),
        err: RefCell::new(String::new()),
    }
}

/// The canary's ledger state directory (`DATG_STATE_DIR`).
fn state_dir(canary: &Cx<'_>) -> PathBuf {
    canary.il.join(".trusty-mpm").join("datg")
}

/// The canary's `ILIO_DIR`.
fn ilio_dir(canary: &Cx<'_>) -> PathBuf {
    canary.il.with_file_name("ilio")
}

/// The canary's `IL_SYNC_LOG`.
fn sync_log(canary: &Cx<'_>) -> PathBuf {
    canary.tasks_db.with_file_name("il-sync-overwrites.jsonl")
}

/// Every store and file a child of the canary writes, with its name in the
/// refusal; `canary` is [`under`]'s context.
fn writers(canary: &Cx<'_>) -> Vec<(&'static str, PathBuf)> {
    let dash = &canary.dash_root;
    let push = |name: &str| canary.tasks_db.with_file_name(name);
    vec![
        // `datg`: state.json, log.jsonl, archive.jsonl, .lock.
        ("IL store", state_dir(canary)),
        // `dashboard-db`: the items, .lock, .id-counters.json, the change log.
        ("dashboard store", dash.clone()),
        // `dashboard-db delete`: beside the store, not in it.
        (
            "dashboard prune log",
            dash.with_file_name("owner-queue-archive")
                .join("pruned.jsonl"),
        ),
        // `ilio._mark_applied`.
        (
            "ilio apply record",
            ilio_dir(canary).join("last-apply.json"),
        ),
        // The sync: an overwritten hand edit, the token push, and the files
        // SQLite may make beside a database it reads.
        ("sync overwrite log", sync_log(canary)),
        ("token push state", push("task-reconcile-push.json")),
        ("token push state", push("task-reconcile-push.json.tmp")),
        ("tasks database", canary.tasks_db.clone()),
    ]
}

/// #13850: the live stores of `cx`, as the other checks and the live
/// writers find them; a relative variable counts from the checkout. The
/// checkout's own stores are listed apart: a symlink may lead them out of it.
/// Test: `the_canary_refuses_a_checkout_store_linked_into_the_root`.
fn live(cx: &Cx<'_>) -> Vec<(&'static str, PathBuf)> {
    let checkout = cx.o.checkout;
    let local = checkout.join("local");
    let mut all = vec![
        ("Architect checkout", checkout.to_path_buf()),
        ("dashboard store", cx.dash_root.clone()),
        ("inbox", cx.inbox.clone()),
        ("IL store", cx.il.clone()),
        ("tasks database", cx.tasks_db.clone()),
        ("ilio directory", local.join("ilio")),
        ("dashboard store", local.join("owner-queue")),
    ];
    for (var, name) in [
        ("DATG_STATE_DIR", "IL store"),
        ("ILIO_DIR", "ilio directory"),
        ("IL_SYNC_LOG", "sync overwrite log"),
    ] {
        if let Some(v) = (cx.o.env)(var).filter(|v| !v.is_empty()) {
            all.push((name, checkout.join(v)));
        }
    }
    all
}

/// `path` with `.` dropped and each `..` taking out the name before it, as
/// the script reads it; no symlink is followed.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(out.components().next_back(), Some(Component::Normal(_))) =>
            {
                out.pop();
            }
            // `..` at the root stays at the root; a leading relative one stays.
            Component::ParentDir if out.has_root() => {}
            _ => out.push(c),
        }
    }
    out
}

/// `path` as the system reads it: the longest leading part that exists,
/// symlinks resolved, then the rest by [`lexical`]. `None` when a part that
/// exists does not resolve (a link to nowhere, no access) or none exists.
fn system(path: &Path) -> Option<PathBuf> {
    let parts: Vec<Component> = path.components().collect();
    for n in (1..=parts.len()).rev() {
        let head: PathBuf = parts[..n].iter().collect();
        match head.canonicalize() {
            Ok(found) => {
                let rest: PathBuf = parts[n..].iter().collect();
                return Some(lexical(&found.join(rest)));
            }
            Err(_) if head.symlink_metadata().is_ok() => return None,
            Err(_) => {}
        }
    }
    None
}

/// Why: a root that overlaps a live store lets the canary write real
/// records, and the script and the system read `..` after a symlink apart.
/// What: true when one of `roots` and one form of `live` (by [`lexical`], its
/// [`real`] path, its [`system`] path) lie one inside the other; a form that
/// cannot be found counts as an overlap.
/// Test: `the_canary_refuses_a_live_store_path_that_climbs_into_the_root`,
/// `the_canary_refuses_a_live_store_it_cannot_resolve`.
fn overlaps(roots: &[PathBuf], live: &Path) -> bool {
    let plain = lexical(live);
    let forms = [real(&plain), system(live)];
    // #13850: fail closed: a store whose real path is unknown may be the root.
    let Some(forms) = forms.into_iter().collect::<Option<Vec<_>>>() else {
        return true;
    };
    std::iter::once(plain)
        .chain(forms)
        .any(|l| roots.iter().any(|r| r.starts_with(&l) || l.starts_with(r)))
}

/// Why: the canary creates and deletes records, so the directory it may
/// write in is the caller's word, never a default, and never a live store.
/// What: the `--canary-root` directory, resolved, when it overlaps none of
/// [`live`] and every one of [`writers`] lies [`inside`] it; else the
/// failure line.
/// Test: `the_canary_writes_nothing_without_a_named_root`,
/// `the_canary_refuses_a_root_that_overlaps_a_live_store`,
/// `the_canary_refuses_a_store_outside_the_named_root`,
/// `the_canary_refuses_each_side_file_outside_the_named_root`,
/// `the_canary_refuses_a_live_store_it_cannot_resolve`.
pub(super) fn named_root(cx: &Cx<'_>) -> Result<PathBuf, String> {
    let Some(named) = &cx.canary_root else {
        return Err("canary: not run: no --canary-root names the stores it may write".to_owned());
    };
    let Ok(root) = named.canonicalize() else {
        return Err("canary: not run: the --canary-root directory does not exist".to_owned());
    };
    // #13850: the live stores are never the canary's, by either reading.
    let roots = [
        root.clone(),
        lexical(&std::path::absolute(named).unwrap_or_else(|_| named.clone())),
    ];
    if let Some((name, _)) = live(cx).into_iter().find(|(_, p)| overlaps(&roots, p)) {
        return Err(format!(
            "canary: not run: --canary-root overlaps the live {name}"
        ));
    }
    let outside = writers(&under(cx, &root))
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
    /// Makes the scratch directory in `root` and sets the environment;
    /// `cx` is [`under`]'s context.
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
        let text = |p: PathBuf| p.to_string_lossy().into_owned();
        *cx.child_env.borrow_mut() = vec![
            ("TMPDIR", text(scratch.clone())),
            // #13850: the root's, over the caller's.
            ("DATG_STATE_DIR", text(state_dir(cx))),
            ("ILIO_DIR", text(ilio_dir(cx))),
            ("IL_SYNC_LOG", text(sync_log(cx))),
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
