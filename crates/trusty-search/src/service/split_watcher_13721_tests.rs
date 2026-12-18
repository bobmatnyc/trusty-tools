//! #13721: the real split watcher, end to end, on Linux and macOS.
//!
//! Why: the watch list is only proven by what the OS then delivers.
//! What: excluded top-level churn stays silent while a sibling edit arrives;
//! a root-level edit arrives through the poll; a new top-level directory is
//! re-armed and rescanned while a new excluded one is not; a root inside
//! `.claude/worktrees/` is watched and its saves are indexed; a start sends one
//! rescan, which indexes a file written before it. Positive waits
//! re-save once per debounce window (`watch_test_support`, #4731); negative
//! windows are short and explicit.
//! Test: this file.

use super::*;

use std::fs;
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex, RwLock};

use crate::core::registry::IndexId;
use crate::core::CodeIndexer;
use crate::service::watch_loop::spawn_watch_loop;
use crate::service::watch_scope::EXCLUDED_TOP_LEVEL;
use crate::service::watch_test_support::{
    await_watch_condition, await_watch_condition_within, start_until_ready,
};
use crate::service::watcher::{FileWatcher, WatchEvent};
use crate::service::IndexedFiles;

type Rx = Arc<Mutex<mpsc::UnboundedReceiver<WatchEvent>>>;

/// A negative window: one poll interval, two debounce windows, one second of
/// margin. Anything the watcher would deliver arrives inside it.
const SILENCE: Duration = Duration::from_secs(4);

/// A positive wait on a root-level edit: two poll intervals, plus the
/// one-second mtime resolution of the poll and the debounce window.
const ROOT_LEVEL_BUDGET: Duration = Duration::from_secs(8);

/// A positive wait on the start rescan and the reconcile it triggers: one
/// debounce window plus margin for a loaded host. No stimulus is re-applied.
const START_RESCAN_BUDGET: Duration = Duration::from_secs(15);

fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    (dir, root)
}

fn start(root: &Path) -> (FileWatcher, Rx) {
    let (tx, rx) = mpsc::unbounded_channel();
    // #9466: a real start can overrun the 5 s bound on a loaded host; retry it.
    let watcher = start_until_ready("split watcher", || {
        FileWatcher::start(root.to_path_buf(), tx.clone())
    });
    (watcher, Arc::new(Mutex::new(rx)))
}

/// Drain everything queued so far; report whether any event matched.
async fn saw(rx: &Rx, want: impl Fn(&WatchEvent) -> bool) -> bool {
    let mut rx = rx.lock().await;
    let mut matched = false;
    while let Ok(event) = rx.try_recv() {
        matched |= want(&event);
    }
    matched
}

/// Wait up to `budget`, changing nothing on disk, for a `Rescan` on `rx`.
async fn rescan_within(rx: &Rx, budget: Duration) -> bool {
    let rx = Arc::clone(rx);
    await_watch_condition_within(
        budget,
        |_| {},
        move || {
            let rx = Arc::clone(&rx);
            async move { saw(&rx, |event| *event == WatchEvent::Rescan).await }
        },
    )
    .await
}

fn is_under(event: &WatchEvent, dir: &Path) -> bool {
    match event {
        WatchEvent::Modified(p) | WatchEvent::Removed(p) => p.starts_with(dir),
        WatchEvent::Rescan => false,
    }
}

fn is_modified(event: &WatchEvent, path: &Path) -> bool {
    matches!(event, WatchEvent::Modified(p) if p == path)
}

/// Why: criterion 1 — churn in each excluded top-level directory produces no
/// event, while a sibling source edit in the same root does.
/// What: every round rewrites a file and adds a new one in every excluded
/// directory for [`SILENCE`]; no event names a path in them. Then an edit to
/// `src/lib.rs` arrives as `Modified`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn excluded_top_level_churn_is_silent_while_a_sibling_edit_arrives() {
    let (_dir, root) = canonical_tempdir();
    // #13721: churn in the colocated storage directory is covered too.
    assert!(EXCLUDED_TOP_LEVEL.contains(&".trusty-search"));
    for name in EXCLUDED_TOP_LEVEL {
        fs::create_dir(root.join(name)).expect("excluded dir");
        fs::write(root.join(name).join("churn.rs"), "fn c() {}\n").expect("churn");
    }
    fs::create_dir(root.join("src")).expect("src");
    let source = root.join("src").join("lib.rs");
    fs::write(&source, "fn lib() {}\n").expect("source");
    let (_watcher, rx) = start(&root);

    let leaked = {
        let (root, rx) = (root.clone(), Arc::clone(&rx));
        let churn_root = root.clone();
        await_watch_condition_within(
            SILENCE,
            move |generation| {
                for name in EXCLUDED_TOP_LEVEL {
                    let dir = churn_root.join(name);
                    fs::write(dir.join("churn.rs"), format!("fn c{generation}() {{}}\n"))
                        .expect("rewrite");
                    fs::write(dir.join(format!("new{generation}.rs")), "fn n() {}\n")
                        .expect("new file");
                }
            },
            move || {
                let (root, rx) = (root.clone(), Arc::clone(&rx));
                async move {
                    saw(&rx, |event| {
                        EXCLUDED_TOP_LEVEL
                            .iter()
                            .any(|name| is_under(event, &root.join(name)))
                    })
                    .await
                }
            },
        )
        .await
    };
    assert!(
        !leaked,
        "an event from an excluded top-level directory arrived"
    );

    let arrived = {
        let (source, rx) = (source.clone(), Arc::clone(&rx));
        let write_to = source.clone();
        await_watch_condition(
            move |generation| {
                fs::write(&write_to, format!("fn lib{generation}() {{}}\n")).expect("edit");
            },
            move || {
                let (source, rx) = (source.clone(), Arc::clone(&rx));
                async move { saw(&rx, |event| is_modified(event, &source)).await }
            },
        )
        .await
    };
    assert!(arrived, "no Modified event for the sibling source edit");
}

/// Why: the root level is polled, not OS-watched; an edit there must still
/// arrive, within a bound set by [`ROOT_POLL_INTERVAL`].
/// What: a root holding only `README.md`; its edits arrive as `Modified`
/// within [`ROOT_LEVEL_BUDGET`].
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn root_level_edit_arrives_through_the_poll() {
    let (_dir, root) = canonical_tempdir();
    let readme = root.join("README.md");
    fs::write(&readme, "readme\n").expect("readme");
    let (_watcher, rx) = start(&root);

    let arrived = {
        let (readme, rx) = (readme.clone(), Arc::clone(&rx));
        let write_to = readme.clone();
        await_watch_condition_within(
            ROOT_LEVEL_BUDGET,
            move |generation| {
                fs::write(&write_to, format!("readme {generation}\n")).expect("edit");
            },
            move || {
                let (readme, rx) = (readme.clone(), Arc::clone(&rx));
                async move { saw(&rx, |event| is_modified(event, &readme)).await }
            },
        )
        .await
    };
    assert!(
        arrived,
        "no Modified event for a root-level file within the bound"
    );
}

/// Why: a top-level directory created after start is re-armed, and the
/// reconcile that covers the re-arm window is requested.
/// What: after start, `fresh/` is created and `fresh/new.rs` re-saved; both a
/// `Rescan` and `Modified(fresh/new.rs)` arrive. Only the re-armed OS watch can
/// deliver the file event: the poll sees `fresh` itself, not its contents.
/// The start's own rescan is consumed first, so the `Rescan` seen is the
/// re-arm's.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_top_level_directory_is_rearmed_and_rescanned() {
    let (_dir, root) = canonical_tempdir();
    fs::create_dir(root.join("src")).expect("src");
    let (_watcher, rx) = start(&root);
    // #13721: `src` is armed, so the start sends its own rescan; drain it.
    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no start Rescan arrived"
    );

    let fresh = root.join("fresh");
    let file = fresh.join("new.rs");
    let seen = Arc::new(std::sync::Mutex::new((false, false)));
    let arrived = {
        let (file, rx, seen) = (file.clone(), Arc::clone(&rx), Arc::clone(&seen));
        let (dir, write_to) = (fresh.clone(), file.clone());
        await_watch_condition(
            move |generation| {
                fs::create_dir_all(&dir).expect("fresh dir");
                fs::write(&write_to, format!("fn new{generation}() {{}}\n")).expect("write");
            },
            move || {
                let (file, rx, seen) = (file.clone(), Arc::clone(&rx), Arc::clone(&seen));
                async move {
                    let mut rx = rx.lock().await;
                    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
                    while let Ok(event) = rx.try_recv() {
                        seen.0 |= event == WatchEvent::Rescan;
                        seen.1 |= is_modified(&event, &file);
                    }
                    seen.0 && seen.1
                }
            },
        )
        .await
    };
    let (rescan, modified) = *seen.lock().unwrap_or_else(|e| e.into_inner());
    assert!(arrived, "rescan: {rescan}, modified: {modified}");
}

/// Why: a new top-level directory with an excluded name must not be armed.
/// What: a root with no directories (poll only); after start `node_modules/`
/// is created and filled for [`SILENCE`] with no event under it and no
/// `Rescan`; a root-level edit then still arrives.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_excluded_top_level_directory_is_not_armed() {
    let (_dir, root) = canonical_tempdir();
    let readme = root.join("README.md");
    fs::write(&readme, "readme\n").expect("readme");
    let (_watcher, rx) = start(&root);

    let excluded = root.join("node_modules");
    let leaked = {
        let (excluded, rx) = (excluded.clone(), Arc::clone(&rx));
        let dir = excluded.clone();
        await_watch_condition_within(
            SILENCE,
            move |generation| {
                fs::create_dir_all(&dir).expect("node_modules");
                fs::write(dir.join(format!("m{generation}.js")), "x\n").expect("write");
            },
            move || {
                let (excluded, rx) = (excluded.clone(), Arc::clone(&rx));
                async move {
                    saw(&rx, |event| {
                        *event == WatchEvent::Rescan || is_under(event, &excluded)
                    })
                    .await
                }
            },
        )
        .await
    };
    assert!(!leaked, "a new excluded directory was armed or reported");

    let arrived = {
        let (readme, rx) = (readme.clone(), Arc::clone(&rx));
        let write_to = readme.clone();
        await_watch_condition_within(
            ROOT_LEVEL_BUDGET,
            move |generation| {
                fs::write(&write_to, format!("readme {generation}\n")).expect("edit");
            },
            move || {
                let (readme, rx) = (readme.clone(), Arc::clone(&rx));
                async move { saw(&rx, |event| is_modified(event, &readme)).await }
            },
        )
        .await
    };
    assert!(
        arrived,
        "the poll stopped after the excluded directory appeared"
    );
}

/// Whether `rel` is in `indexer`'s indexed file set.
async fn is_indexed(indexer: &Arc<RwLock<CodeIndexer>>, rel: &str) -> bool {
    let files = indexer.read().await.indexed_file_set().await;
    files.is_ok_and(|files| files.iter().any(|f| f == rel))
}

/// Run a watch loop over `root` and require that a file written after the
/// start reconcile has finished is indexed (#13721).
///
/// Why: the start rescan reconciles the root once, so a file written right
/// after the start can be indexed by that walk with no watcher event at all.
/// What: `src/early.rs` is written before the start. The start rescan's
/// reconcile walks the root into a list before it indexes anything, so once
/// `src/early.rs` is indexed that walk can no longer see a new file. The start
/// sends one rescan and nothing here changes a top-level entry, so no later
/// rescan follows. Only then is `src/late.rs` written, re-saved once per
/// debounce window; it is indexed only if the watcher delivers its event.
async fn assert_a_save_after_start_is_indexed(root: &Path, name: &str) {
    fs::create_dir_all(root.join("src")).expect("src");
    fs::write(root.join("src").join("early.rs"), "fn early() {}\n").expect("early");
    let indexer = Arc::new(RwLock::new(CodeIndexer::new(name, root.to_path_buf())));
    let tracker = IndexedFiles::new();
    let _task = start_until_ready("watch loop", || {
        spawn_watch_loop(
            root,
            IndexId::new(name),
            Arc::clone(&indexer),
            tracker.clone(),
            Arc::new(crate::core::file_events::FileEventFeed::new()),
        )
    });

    let reconciled = {
        let indexer = Arc::clone(&indexer);
        await_watch_condition_within(
            START_RESCAN_BUDGET,
            |_| {},
            move || {
                let indexer = Arc::clone(&indexer);
                async move { is_indexed(&indexer, "src/early.rs").await }
            },
        )
        .await
    };
    assert!(reconciled, "the start reconcile did not finish for {name}");

    let file = root.join("src").join("late.rs");
    let indexed = {
        let indexer = Arc::clone(&indexer);
        await_watch_condition(
            |generation| {
                fs::write(&file, format!("fn late_{generation}() {{}}\n")).expect("write");
            },
            move || {
                let indexer = Arc::clone(&indexer);
                async move { is_indexed(&indexer, "src/late.rs").await }
            },
        )
        .await
    };
    assert!(indexed, "a save after the start was not indexed for {name}");
}

/// Why: criterion 2 end to end — an index rooted at `.claude/worktrees/<id>`
/// is watched, and the watch loop indexes its saves rather than dropping them
/// on the root's own path.
/// What: a watch loop over `<tmp>/.claude/worktrees/x`; a save made after the
/// start reconcile finished is indexed (`assert_a_save_after_start_is_indexed`).
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_inside_claude_worktrees_is_watched_and_indexed() {
    let (_dir, base) = canonical_tempdir();
    let root = base.join(".claude").join("worktrees").join("x");
    assert_a_save_after_start_is_indexed(&root, "claude-worktree-watch-13721").await;
}

/// Why: criterion 2 for the other worktree layout, `.worktrees/<id>`.
/// What: as `a_root_inside_claude_worktrees_is_watched_and_indexed`, for a
/// root at `<tmp>/.worktrees/x`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_inside_dot_worktrees_is_watched_and_indexed() {
    let (_dir, base) = canonical_tempdir();
    let root = base.join(".worktrees").join("x");
    assert_a_save_after_start_is_indexed(&root, "dot-worktree-watch-13721").await;
}

/// Why: arming each top-level child recreates the FSEvents stream, so edits
/// made during the start are lost; the start must request one reconcile.
/// What: a root with three top-level directories; with no file change, one
/// `Rescan` arrives within [`START_RESCAN_BUDGET`] and no second one follows
/// within [`SILENCE`].
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_sends_one_rescan_with_no_file_change() {
    let (_dir, root) = canonical_tempdir();
    for name in ["a", "b", "c"] {
        fs::create_dir(root.join(name)).expect("dir");
        fs::write(root.join(name).join("x.rs"), "fn x() {}\n").expect("file");
    }
    let (_watcher, rx) = start(&root);

    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no Rescan arrived after the start"
    );
    assert!(
        !rescan_within(&rx, SILENCE).await,
        "a second Rescan arrived for one start"
    );
}

/// Why: an edit made during the start, for which no watcher event is ever
/// delivered, is still indexed.
/// What: `src/early.rs` is written before the watch loop starts, so no event
/// can exist for it; nothing is written afterwards. The start's rescan runs
/// the reconcile, which indexes it within [`START_RESCAN_BUDGET`]. Setup as in
/// `a_root_inside_claude_worktrees_is_watched_and_indexed`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_written_before_start_is_indexed_by_the_start_rescan() {
    let (_dir, root) = canonical_tempdir();
    fs::create_dir(root.join("src")).expect("src");
    fs::create_dir(root.join("docs")).expect("docs");
    fs::write(root.join("src").join("early.rs"), "fn early() {}\n").expect("early");
    let name = "start-rescan-watch-13721";
    let indexer = Arc::new(RwLock::new(CodeIndexer::new(name, root.clone())));
    let tracker = IndexedFiles::new();
    let _task = start_until_ready("watch loop", || {
        spawn_watch_loop(
            &root,
            IndexId::new(name),
            Arc::clone(&indexer),
            tracker.clone(),
            Arc::new(crate::core::file_events::FileEventFeed::new()),
        )
    });

    let indexed = {
        let indexer = Arc::clone(&indexer);
        await_watch_condition_within(
            START_RESCAN_BUDGET,
            |_| {},
            move || {
                let indexer = Arc::clone(&indexer);
                async move {
                    let files = indexer.read().await.indexed_file_set().await;
                    files.is_ok_and(|files| files.iter().any(|f| f == "src/early.rs"))
                }
            },
        )
        .await
    };
    assert!(
        indexed,
        "a file written before the start was not indexed by the start rescan"
    );
}

/// Wait until the wall clock is at least one second past `path`'s mtime, so a
/// change made next moves the poll's whole-second mtime forward. Bounded at
/// five seconds; an mtime in the future ends the wait at the bound.
async fn wait_past_mtime_second(path: &Path) {
    let mtime = fs::metadata(path)
        .and_then(|m| m.modified())
        .expect("mtime");
    for _ in 0..100 {
        let elapsed = std::time::SystemTime::now().duration_since(mtime);
        if elapsed.is_ok_and(|d| d >= Duration::from_secs(1)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Why: inotify drops its watch when an armed top-level directory is deleted;
/// a directory recreated under the same name must be watched again, or its
/// files are never indexed live.
/// What: `d` is armed and the start rescan drained. Once the clock is past the
/// whole-second mtimes the poll compares, `d` is removed and recreated and
/// `d/f.rs` written. Either `Modified(d/f.rs)` or a `Rescan` must arrive, and
/// then a new file `d/g.rs` must arrive as `Modified`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recreated_top_level_directory_is_rearmed() {
    let (_dir, root) = canonical_tempdir();
    let dir = root.join("d");
    fs::create_dir(&dir).expect("d");
    fs::write(dir.join("x.rs"), "fn x() {}\n").expect("x");
    let (_watcher, rx) = start(&root);
    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no start Rescan arrived"
    );
    wait_past_mtime_second(&root).await;
    wait_past_mtime_second(&dir).await;
    saw(&rx, |_| false).await;

    fs::remove_dir_all(&dir).expect("remove d");
    fs::create_dir(&dir).expect("recreate d");
    let first = dir.join("f.rs");
    fs::write(&first, "fn f() {}\n").expect("f");
    let healed = {
        let (first, rx) = (first.clone(), Arc::clone(&rx));
        let write_to = first.clone();
        await_watch_condition(
            move |generation| {
                fs::write(&write_to, format!("fn f{generation}() {{}}\n")).expect("rewrite f");
            },
            move || {
                let (first, rx) = (first.clone(), Arc::clone(&rx));
                async move {
                    saw(&rx, |event| {
                        *event == WatchEvent::Rescan || is_modified(event, &first)
                    })
                    .await
                }
            },
        )
        .await
    };
    assert!(
        healed,
        "neither Modified(d/f.rs) nor a Rescan arrived after d was recreated"
    );

    let later = dir.join("g.rs");
    let delivered = {
        let (later, rx) = (later.clone(), Arc::clone(&rx));
        let write_to = later.clone();
        await_watch_condition(
            move |generation| {
                fs::write(&write_to, format!("fn g{generation}() {{}}\n")).expect("write g");
            },
            move || {
                let (later, rx) = (later.clone(), Arc::clone(&rx));
                async move { saw(&rx, |event| is_modified(event, &later)).await }
            },
        )
        .await
    };
    assert!(
        delivered,
        "a later edit under the recreated d was not delivered"
    );
}

/// Wait, re-saving `path` once per debounce window, for `Modified(path)`.
async fn modified_arrives(rx: &Rx, path: &Path) -> bool {
    let (path, rx) = (path.to_path_buf(), Arc::clone(rx));
    let write_to = path.clone();
    await_watch_condition(
        move |generation| {
            fs::write(&write_to, format!("fn w{generation}() {{}}\n")).expect("write");
        },
        move || {
            let (path, rx) = (path.clone(), Arc::clone(&rx));
            async move { saw(&rx, |event| is_modified(event, &path)).await }
        },
    )
    .await
}

/// Why: inotify reports a rename of an armed top-level directory as
/// `MOVE_SELF` and keeps the watch on the moved inode, so after
/// `mv d d.old && mkdir d` the new `d` was never watched; the moved tree must
/// also keep delivering under its new name.
/// What: `d/sub/x.rs` is armed and the start rescan drained. Once the clock is
/// past the whole-second mtimes, `d` is renamed to `d.old`, `d` recreated and
/// `d/f.rs` written. `Modified(d/f.rs)` or a `Rescan` must arrive, then a new
/// `d/g.rs` must arrive as `Modified`, then a new `d.old/h.rs` must arrive as
/// `Modified` with that exact path once the poll has armed `d.old`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_and_recreated_top_level_directory_is_rearmed() {
    let (_dir, root) = canonical_tempdir();
    let dir = root.join("d");
    fs::create_dir_all(dir.join("sub")).expect("d/sub");
    fs::write(dir.join("sub").join("x.rs"), "fn x() {}\n").expect("x");
    let (_watcher, rx) = start(&root);
    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no start Rescan arrived"
    );
    wait_past_mtime_second(&root).await;
    wait_past_mtime_second(&dir).await;
    saw(&rx, |_| false).await;

    let moved = root.join("d.old");
    fs::rename(&dir, &moved).expect("rename d");
    fs::create_dir(&dir).expect("recreate d");
    let first = dir.join("f.rs");
    fs::write(&first, "fn f() {}\n").expect("f");
    let healed = {
        let (first, rx) = (first.clone(), Arc::clone(&rx));
        let write_to = first.clone();
        await_watch_condition(
            move |generation| {
                fs::write(&write_to, format!("fn f{generation}() {{}}\n")).expect("rewrite f");
            },
            move || {
                let (first, rx) = (first.clone(), Arc::clone(&rx));
                async move {
                    saw(&rx, |event| {
                        *event == WatchEvent::Rescan || is_modified(event, &first)
                    })
                    .await
                }
            },
        )
        .await
    };
    assert!(
        healed,
        "neither Modified(d/f.rs) nor a Rescan arrived after d was renamed and recreated"
    );
    assert!(
        modified_arrives(&rx, &dir.join("g.rs")).await,
        "a later edit under the recreated d was not delivered"
    );
    assert!(
        modified_arrives(&rx, &moved.join("h.rs")).await,
        "an edit under the renamed d.old was not delivered under its new path"
    );
}

/// Whether `event` names a path strictly inside `dir` (not `dir` itself, which
/// the root-level poll reports when `dir` is renamed away).
fn is_inside(event: &WatchEvent, dir: &Path) -> bool {
    match event {
        WatchEvent::Modified(p) | WatchEvent::Removed(p) => p != dir && p.starts_with(dir),
        WatchEvent::Rescan => false,
    }
}

/// [`modified_arrives`], also reporting whether any event drained meanwhile
/// named a path inside `stale`.
async fn modified_arrives_none_inside(rx: &Rx, path: &Path, stale: &Path) -> (bool, bool) {
    let leaked = Arc::new(AtomicBool::new(false));
    let (path, stale, rx, flag) = (
        path.to_path_buf(),
        stale.to_path_buf(),
        Arc::clone(rx),
        Arc::clone(&leaked),
    );
    let write_to = path.clone();
    let arrived = await_watch_condition(
        move |generation| {
            fs::write(&write_to, format!("fn w{generation}() {{}}\n")).expect("write");
        },
        move || {
            let (path, stale, rx, flag) = (
                path.clone(),
                stale.clone(),
                Arc::clone(&rx),
                Arc::clone(&flag),
            );
            async move {
                saw(&rx, |event| {
                    if is_inside(event, &stale) {
                        flag.store(true, Ordering::SeqCst);
                    }
                    is_modified(event, &path)
                })
                .await
            }
        },
    )
    .await;
    (arrived, leaked.load(Ordering::SeqCst))
}

/// Why: T2 of #13721 — inotify's watches follow the moved inode, so after
/// `mv d e` the tree could keep reporting under `d/...`, or lose the watch on
/// `e` itself when `d` is unwatched after `e` is armed.
/// What: `d/sub/x.rs` is armed and the start rescan drained. `d` is renamed
/// to `e` and the `Rescan` of the next poll cycle awaited. A new file directly
/// in `e` and one in `e/sub` must each arrive as `Modified` under `e/...`, and
/// no event drained meanwhile may name a path inside `d`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_top_level_directory_is_watched_under_its_new_name() {
    let (_dir, root) = canonical_tempdir();
    let dir = root.join("d");
    fs::create_dir_all(dir.join("sub")).expect("d/sub");
    fs::write(dir.join("sub").join("x.rs"), "fn x() {}\n").expect("x");
    let (_watcher, rx) = start(&root);
    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no start Rescan arrived"
    );
    saw(&rx, |_| false).await;

    let renamed = root.join("e");
    fs::rename(&dir, &renamed).expect("rename d");
    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no Rescan arrived after d was renamed to e"
    );
    let (top, top_leaked) = modified_arrives_none_inside(&rx, &renamed.join("t.rs"), &dir).await;
    assert!(top, "a new file directly in e was not delivered under e");
    let (deep, deep_leaked) =
        modified_arrives_none_inside(&rx, &renamed.join("sub").join("y.rs"), &dir).await;
    assert!(deep, "a new file in e/sub was not delivered under e/sub");
    assert!(
        !top_leaked && !deep_leaked,
        "an event under the old name d arrived after the rename"
    );
}

/// Rewrite and add files in the moved tree `moved` for [`SILENCE`]; report
/// whether any event named a path inside `moved` or inside its old name
/// `stale`.
async fn moved_tree_leaks(rx: &Rx, moved: &Path, stale: &Path) -> bool {
    let (moved, stale, rx) = (moved.to_path_buf(), stale.to_path_buf(), Arc::clone(rx));
    let write_in = moved.clone();
    await_watch_condition_within(
        SILENCE,
        move |generation| {
            fs::write(
                write_in.join("sub").join("x.rs"),
                format!("fn x{generation}() {{}}\n"),
            )
            .expect("rewrite x");
            fs::write(write_in.join(format!("n{generation}.rs")), "fn n() {}\n").expect("add");
        },
        move || {
            let (moved, stale, rx) = (moved.clone(), stale.clone(), Arc::clone(&rx));
            async move {
                saw(&rx, |event| {
                    is_inside(event, &moved) || is_inside(event, &stale)
                })
                .await
            }
        },
    )
    .await
}

/// Rename the armed top-level directory `root/d` to `to`, then require that
/// the moved tree is silent and that a sibling edit still arrives (#13721).
///
/// What: `d/sub/x.rs` and `s/k.rs` are armed and the start rescan drained.
/// `d` is renamed to `to` and the `Rescan` of the next poll cycle awaited. For
/// [`SILENCE`] the moved tree is written to (`moved_tree_leaks`) with no event
/// naming a path inside `d` or `to`; then an edit to `s/k.rs` must arrive as
/// `Modified`, so a watcher that delivers nothing fails.
async fn assert_a_tree_moved_away_is_silent(root: &Path, to: &Path) {
    let dir = root.join("d");
    fs::create_dir_all(dir.join("sub")).expect("d/sub");
    fs::write(dir.join("sub").join("x.rs"), "fn x() {}\n").expect("x");
    fs::create_dir(root.join("s")).expect("s");
    let sibling = root.join("s").join("k.rs");
    fs::write(&sibling, "fn k() {}\n").expect("k");
    let (_watcher, rx) = start(root);
    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no start Rescan arrived"
    );
    saw(&rx, |_| false).await;

    fs::rename(&dir, to).expect("rename d");
    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no Rescan arrived after d was renamed away"
    );
    assert!(
        !moved_tree_leaks(&rx, to, &dir).await,
        "an event from the moved-away tree arrived"
    );
    assert!(
        modified_arrives(&rx, &sibling).await,
        "a sibling edit was not delivered after d was renamed away"
    );
}

/// Why: T3 of #13721 — a top-level directory moved out of the root must stop
/// delivering; inotify's watches follow the moved inode and would keep
/// reporting it under the stale name `d/...`.
/// What: `d` is moved to a sibling temporary directory; see
/// `assert_a_tree_moved_away_is_silent`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_top_level_directory_moved_out_of_the_root_is_silent() {
    let (_dir, root) = canonical_tempdir();
    let (_outside_dir, outside) = canonical_tempdir();
    assert_a_tree_moved_away_is_silent(&root, &outside.join("d")).await;
}

/// Why: T3 of #13721 — a top-level directory renamed to an excluded name must
/// stop delivering, as an excluded directory is never watched.
/// What: `d` is renamed to `node_modules`; see
/// `assert_a_tree_moved_away_is_silent`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_top_level_directory_renamed_to_an_excluded_name_is_silent() {
    let (_dir, root) = canonical_tempdir();
    let excluded = root.join("node_modules");
    assert_a_tree_moved_away_is_silent(&root, &excluded).await;
}

/// Why: only a removal of a direct child of the root can leave a stale entry
/// in the armed set; deletions deeper down must not queue re-arms.
/// What: a removal of `/r/d` is noted; a removal of `/r/d/x.rs` and a
/// modification of `/r/e` are not.
/// Test: this test.
#[test]
fn only_a_removed_top_level_path_is_noted() {
    let root = PathBuf::from("/r");
    let removals = std::sync::Mutex::new(TopRemovals {
        root: Some(root.clone()),
        ..TopRemovals::default()
    });
    let removal = |path: &str| {
        Event::new(EventKind::Remove(notify::event::RemoveKind::Any)).add_path(PathBuf::from(path))
    };
    note_top_level_removal(&removals, &removal("/r/d"));
    note_top_level_removal(&removals, &removal("/r/d/x.rs"));
    note_top_level_removal(
        &removals,
        &Event::new(EventKind::Modify(notify::event::ModifyKind::Any)).add_path(root.join("e")),
    );
    let noted = std::mem::take(&mut lock(&removals).removed);
    assert_eq!(noted, HashSet::from([root.join("d")]));
}

/// Why: a rename away is the one other way an armed top-level directory's
/// watch leaves its name (inotify `MOVE_SELF`); an ordinary change to the
/// directory must not cause a re-arm.
/// What: `Modify(Name(From))` on `/r/d` is noted as renamed; the same on
/// `/r/d/x.rs`, and a metadata, content, any-kind or `Name(Any)` modify of
/// `/r/e`, are noted nowhere.
/// Test: this test.
#[test]
fn only_a_renamed_away_top_level_path_is_noted() {
    use notify::event::{DataChange, MetadataKind, ModifyKind, RenameMode};
    let root = PathBuf::from("/r");
    let removals = std::sync::Mutex::new(TopRemovals {
        root: Some(root.clone()),
        ..TopRemovals::default()
    });
    let modify =
        |kind: ModifyKind, path: PathBuf| Event::new(EventKind::Modify(kind)).add_path(path);
    let renamed_from = ModifyKind::Name(RenameMode::From);
    note_top_level_removal(&removals, &modify(renamed_from, root.join("d")));
    note_top_level_removal(
        &removals,
        &modify(renamed_from, root.join("d").join("x.rs")),
    );
    for kind in [
        ModifyKind::Metadata(MetadataKind::WriteTime),
        ModifyKind::Metadata(MetadataKind::Any),
        ModifyKind::Data(DataChange::Any),
        ModifyKind::Any,
        ModifyKind::Name(RenameMode::Any),
    ] {
        note_top_level_removal(&removals, &modify(kind, root.join("e")));
    }
    let mut guard = lock(&removals);
    assert_eq!(
        std::mem::take(&mut guard.renamed),
        HashSet::from([root.join("d")])
    );
    assert!(guard.removed.is_empty(), "a rename was noted as a removal");
}

/// Why: a failed re-arm used to send no rescan and say nothing above debug,
/// so the directory's files were never indexed live.
/// What: an `Err` result asks for a rescan and leaves the directory unarmed,
/// so a later poll event retries it; a later `Ok` records it.
/// Test: this test.
#[test]
fn a_failed_rearm_rescans_and_stays_unarmed() {
    let dir = PathBuf::from("/r/d");
    let mut armed = HashSet::new();
    let refused = Err(notify::Error::generic("refused"));
    assert!(
        record_rearm(&mut armed, &dir, refused),
        "a failed re-arm must request a rescan"
    );
    assert!(
        !armed.contains(&dir),
        "a failed re-arm was recorded as armed"
    );
    assert!(record_rearm(&mut armed, &dir, Ok(())), "an arm must rescan");
    assert!(
        armed.contains(&dir),
        "a later successful re-arm was not recorded"
    );
}
