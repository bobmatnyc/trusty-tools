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

/// Why: criterion 2 end to end — an index rooted at `.claude/worktrees/<id>`
/// is watched, and the watch loop indexes its saves rather than dropping them
/// on the root's own path.
/// What: a watch loop over `<tmp>/.claude/worktrees/x`; re-saving `src/a.rs`
/// lands it in the index.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_inside_claude_worktrees_is_watched_and_indexed() {
    let (_dir, base) = canonical_tempdir();
    let root = base.join(".claude").join("worktrees").join("x");
    fs::create_dir_all(root.join("src")).expect("src");
    let name = "claude-worktree-watch-13721";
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

    let file = root.join("src").join("a.rs");
    let indexed = {
        let indexer = Arc::clone(&indexer);
        await_watch_condition(
            |generation| {
                fs::write(&file, format!("fn a_{generation}() {{}}\n")).expect("write");
            },
            move || {
                let indexer = Arc::clone(&indexer);
                async move {
                    let files = indexer.read().await.indexed_file_set().await;
                    files.is_ok_and(|files| files.iter().any(|f| f == "src/a.rs"))
                }
            },
        )
        .await
    };
    assert!(
        indexed,
        "a save under a root inside .claude/worktrees was not indexed"
    );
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

/// Why: the Architect's criterion — an edit made during the start, for which
/// no watcher event is ever delivered, is still indexed.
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
