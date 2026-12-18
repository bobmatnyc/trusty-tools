//! #13721: the split watcher and `FileWatcher` end to end, through the real
//! OS backend.
//!
//! Why: the watch list is only proven by what the OS then delivers.
//! What: the split-logic tests build `SplitRootWatcher` directly
//! (`start_split`), so they run on every backend: excluded top-level churn
//! stays silent while a sibling edit arrives; a root-level edit arrives
//! through the poll; a new top-level directory is re-armed and rescanned while
//! a new excluded one is not; a start sends one rescan, whose reconcile indexes
//! a file written before it; a recreated top-level directory is re-armed. The
//! `FileWatcher` tests (`start`) follow the host: the split on FSEvents
//! (macOS), main's single recursive watch elsewhere (`splits`). The four
//! renamed-tree tests run through `FileWatcher`; their split assertions run on
//! macOS only. Positive waits re-save once per debounce window
//! (`watch_test_support`, #4731); negative windows are short and explicit.
//! Test: this file.

use super::*;

use std::fs;
use std::sync::Arc;

use tokio::sync::{mpsc, Mutex, RwLock};

use crate::core::registry::IndexId;
use crate::core::CodeIndexer;
use notify_debouncer_mini::Debouncer;

use crate::service::watch_loop::spawn_watch_loop;
use crate::service::watch_rescan::reconcile_registered;
use crate::service::watch_roots::WatchedRoot;
use crate::service::watch_scope::EXCLUDED_TOP_LEVEL;
use crate::service::watch_test_support::{
    await_watch_condition, await_watch_condition_within, start_until_ready, WATCH_BUDGET,
};
use crate::service::watcher::{
    debounced_watch, watch_mode_for, FileWatcher, WatchEvent, WatchMode,
};
use crate::service::watcher_start::{start_bounded, WATCHER_START_BOUND};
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

/// Whether `FileWatcher` splits roots on this host's OS backend (#13721):
/// true on FSEvents (macOS) only.
fn splits() -> bool {
    watch_mode_for(RecommendedWatcher::kind()) == WatchMode::Split
}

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

/// Start `SplitRootWatcher` on `root` directly, whatever the host's backend
/// (#13721), through the debouncer `FileWatcher` uses, within the same bound.
fn start_split(root: &Path) -> (Debouncer<SplitRootWatcher>, Rx) {
    let (tx, rx) = mpsc::unbounded_channel();
    // #9466: a real start can overrun the 5 s bound on a loaded host; retry it.
    let watcher = start_until_ready("split watcher", || {
        let (path, tx) = (root.to_path_buf(), tx.clone());
        start_bounded(root, WATCHER_START_BOUND, move || {
            debounced_watch::<SplitRootWatcher>(&path, tx)
        })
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

/// After a start, require the split's one start `Rescan`; on a single
/// recursive watch require that none arrives within [`SILENCE`] (#13721).
async fn expect_start_rescan_only_when_split(rx: &Rx) {
    if splits() {
        assert!(
            rescan_within(rx, START_RESCAN_BUDGET).await,
            "no start Rescan arrived"
        );
    } else {
        assert!(
            !rescan_within(rx, SILENCE).await,
            "a start Rescan arrived on a single recursive watch"
        );
    }
}

/// Wait, re-saving `path` once per debounce window, for any file event whose
/// file name is `path`'s (#13721). A single recursive watch may report a
/// renamed tree under either name, so only the name is matched.
async fn named_event_arrives(rx: &Rx, path: &Path) -> bool {
    let (rx, write_to) = (Arc::clone(rx), path.to_path_buf());
    let name = path.file_name().map(std::ffi::OsStr::to_os_string);
    await_watch_condition(
        move |generation| {
            fs::write(&write_to, format!("fn w{generation}() {{}}\n")).expect("write");
        },
        move || {
            let (rx, name) = (Arc::clone(&rx), name.clone());
            async move {
                saw(&rx, |event| match event {
                    WatchEvent::Modified(p) | WatchEvent::Removed(p) => {
                        p.file_name() == name.as_deref()
                    }
                    WatchEvent::Rescan => false,
                })
                .await
            }
        },
    )
    .await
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
/// What: on the split, built directly (`start_split`): every round rewrites a
/// file and adds a new one in every excluded directory for [`SILENCE`]; no
/// event names a path in them. Then an edit to `src/lib.rs` arrives as
/// `Modified`.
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
    let (_watcher, rx) = start_split(&root);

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
/// What: on the split, built directly, a root holding only `README.md` (no OS
/// watch at all); its edits arrive as `Modified` within [`ROOT_LEVEL_BUDGET`].
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn root_level_edit_arrives_through_the_poll() {
    let (_dir, root) = canonical_tempdir();
    let readme = root.join("README.md");
    fs::write(&readme, "readme\n").expect("readme");
    let (_watcher, rx) = start_split(&root);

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
/// re-arm's. The split is built directly.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_top_level_directory_is_rearmed_and_rescanned() {
    let (_dir, root) = canonical_tempdir();
    fs::create_dir(root.join("src")).expect("src");
    let (_watcher, rx) = start_split(&root);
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
/// `Rescan`; a root-level edit then still arrives. The split is built
/// directly.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_excluded_top_level_directory_is_not_armed() {
    let (_dir, root) = canonical_tempdir();
    let readme = root.join("README.md");
    fs::write(&readme, "readme\n").expect("readme");
    let (_watcher, rx) = start_split(&root);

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
/// #13721: a single recursive watch sends no start rescan, so nothing indexes
/// `src/early.rs` and its wait is skipped. `saved_indexed` false requires
/// instead that `src/late.rs`, re-saved for [`SILENCE`], is not indexed.
async fn assert_a_save_after_start_is_indexed(root: &Path, name: &str, saved_indexed: bool) {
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

    if splits() {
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
    }

    let file = root.join("src").join("late.rs");
    let budget = if saved_indexed { WATCH_BUDGET } else { SILENCE };
    let indexed = {
        let indexer = Arc::clone(&indexer);
        await_watch_condition_within(
            budget,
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
    assert_eq!(
        indexed, saved_indexed,
        "a save after the start for {name}: indexed {indexed}"
    );
}

/// Why: criterion 2 end to end — on FSEvents an index rooted at
/// `.claude/worktrees/<id>` is watched, and the watch loop indexes its saves
/// rather than dropping them on the root's own path. #13721: off FSEvents the
/// consumer keeps main's whole-path skip test, which drops them.
/// What: a watch loop over `<tmp>/.claude/worktrees/x`; a save made after the
/// start reconcile finished is indexed on FSEvents and not indexed elsewhere
/// (`assert_a_save_after_start_is_indexed`).
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_save_under_a_claude_worktrees_root_is_indexed_on_fsevents_only() {
    let (_dir, base) = canonical_tempdir();
    let root = base.join(".claude").join("worktrees").join("x");
    assert_a_save_after_start_is_indexed(&root, "claude-worktree-watch-13721", splits()).await;
}

/// Why: criterion 2 for the other worktree layout, `.worktrees/<id>`, which
/// main's skip test does not name.
/// What: as `a_save_under_a_claude_worktrees_root_is_indexed_on_fsevents_only`,
/// for a root at `<tmp>/.worktrees/x`; the save is indexed on every backend.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_inside_dot_worktrees_is_watched_and_indexed() {
    let (_dir, base) = canonical_tempdir();
    let root = base.join(".worktrees").join("x");
    assert_a_save_after_start_is_indexed(&root, "dot-worktree-watch-13721", true).await;
}

/// Why: arming each top-level child recreates the FSEvents stream, so edits
/// made during the start are lost; the start must request one reconcile.
/// What: a root with three top-level directories; with no file change, one
/// `Rescan` arrives within [`START_RESCAN_BUDGET`] and no second one follows
/// within [`SILENCE`]. The split is built directly.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_sends_one_rescan_with_no_file_change() {
    let (_dir, root) = canonical_tempdir();
    for name in ["a", "b", "c"] {
        fs::create_dir(root.join(name)).expect("dir");
        fs::write(root.join(name).join("x.rs"), "fn x() {}\n").expect("file");
    }
    let (_watcher, rx) = start_split(&root);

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
/// What: `src/early.rs` is written before the split (built directly) starts,
/// so no event can exist for it; nothing is written afterwards. The start's
/// `Rescan` arrives within [`START_RESCAN_BUDGET`], and the reconcile the
/// watch loop runs for it (`reconcile_registered`) indexes the file.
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
    let (_watcher, rx) = start_split(&root);

    assert!(
        rescan_within(&rx, START_RESCAN_BUDGET).await,
        "no Rescan arrived after the start"
    );
    let roots = [WatchedRoot::new(&root, None)];
    let stats = reconcile_registered(&IndexId::new(name), &roots, &indexer, &tracker, None)
        .await
        .expect("start reconcile");
    assert!(
        is_indexed(&indexer, "src/early.rs").await,
        "a file written before the start was not indexed by the start rescan: {stats:?}"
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

/// Why: a deleted top-level directory stays recorded as armed (and inotify
/// drops its watch); a directory recreated under the same name must be
/// watched again, or its files are never indexed live.
/// What: on the split, built directly, `d` is armed and the start rescan
/// drained. Once the clock is past the whole-second mtimes the poll compares,
/// `d` is removed and recreated and `d/f.rs` written. Either
/// `Modified(d/f.rs)` or a `Rescan` must arrive, and then a new file `d/g.rs`
/// must arrive as `Modified`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_recreated_top_level_directory_is_rearmed() {
    let (_dir, root) = canonical_tempdir();
    let dir = root.join("d");
    fs::create_dir(&dir).expect("d");
    fs::write(dir.join("x.rs"), "fn x() {}\n").expect("x");
    let (_watcher, rx) = start_split(&root);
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
/// `Modified` with that exact path once the poll has armed `d.old`. #13721:
/// through `FileWatcher`, so the split assertions run on FSEvents (macOS)
/// only; on a single recursive watch no start rescan arrives, and the edit
/// under `d.old` must arrive under either name, as main reports it.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_and_recreated_top_level_directory_is_rearmed() {
    let (_dir, root) = canonical_tempdir();
    let dir = root.join("d");
    fs::create_dir_all(dir.join("sub")).expect("d/sub");
    fs::write(dir.join("sub").join("x.rs"), "fn x() {}\n").expect("x");
    let (_watcher, rx) = start(&root);
    expect_start_rescan_only_when_split(&rx).await;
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
    if splits() {
        assert!(
            modified_arrives(&rx, &moved.join("h.rs")).await,
            "an edit under the renamed d.old was not delivered under its new path"
        );
    } else {
        assert!(
            named_event_arrives(&rx, &moved.join("h.rs")).await,
            "an edit under the renamed d.old was not delivered"
        );
    }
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
/// no event drained meanwhile may name a path inside `d`. #13721: through
/// `FileWatcher`, so these split assertions run on FSEvents (macOS) only; on a
/// single recursive watch no start or rename `Rescan` is awaited, and both
/// new files must arrive under either name, as main reports them.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renamed_top_level_directory_is_watched_under_its_new_name() {
    let (_dir, root) = canonical_tempdir();
    let dir = root.join("d");
    fs::create_dir_all(dir.join("sub")).expect("d/sub");
    fs::write(dir.join("sub").join("x.rs"), "fn x() {}\n").expect("x");
    let (_watcher, rx) = start(&root);
    expect_start_rescan_only_when_split(&rx).await;
    saw(&rx, |_| false).await;

    let renamed = root.join("e");
    fs::rename(&dir, &renamed).expect("rename d");
    if !splits() {
        assert!(
            named_event_arrives(&rx, &renamed.join("t.rs")).await,
            "a new file directly in e was not delivered"
        );
        assert!(
            named_event_arrives(&rx, &renamed.join("sub").join("y.rs")).await,
            "a new file in e/sub was not delivered"
        );
        return;
    }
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
/// `Modified`, so a watcher that delivers nothing fails. #13721: on a single
/// recursive watch no start or rename `Rescan` is awaited and the moved tree
/// is kept as main watches it; only the sibling edit is required.
async fn assert_a_tree_moved_away_is_silent(root: &Path, to: &Path) {
    let dir = root.join("d");
    fs::create_dir_all(dir.join("sub")).expect("d/sub");
    fs::write(dir.join("sub").join("x.rs"), "fn x() {}\n").expect("x");
    fs::create_dir(root.join("s")).expect("s");
    let sibling = root.join("s").join("k.rs");
    fs::write(&sibling, "fn k() {}\n").expect("k");
    let (_watcher, rx) = start(root);
    expect_start_rescan_only_when_split(&rx).await;
    saw(&rx, |_| false).await;

    fs::rename(&dir, to).expect("rename d");
    if splits() {
        assert!(
            rescan_within(&rx, START_RESCAN_BUDGET).await,
            "no Rescan arrived after d was renamed away"
        );
        assert!(
            !moved_tree_leaks(&rx, to, &dir).await,
            "an event from the moved-away tree arrived"
        );
    }
    assert!(
        modified_arrives(&rx, &sibling).await,
        "a sibling edit was not delivered after d was renamed away"
    );
}

/// Why: T3 of #13721 — on the split a top-level directory moved out of the
/// root must stop delivering, and a sibling edit must still arrive.
/// What: `d` is moved to a sibling temporary directory; see
/// `assert_a_tree_moved_away_is_silent`. Through `FileWatcher`: the silence
/// assertion runs on FSEvents (macOS) only; every backend requires the
/// sibling edit.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_directory_moved_out_of_the_root_is_silent_on_fsevents_and_a_sibling_edit_arrives() {
    let (_dir, root) = canonical_tempdir();
    let (_outside_dir, outside) = canonical_tempdir();
    assert_a_tree_moved_away_is_silent(&root, &outside.join("d")).await;
}

/// Why: T3 of #13721 — on the split a top-level directory renamed to an
/// excluded name must stop delivering, as an excluded directory is never
/// watched, and a sibling edit must still arrive.
/// What: `d` is renamed to `node_modules`; see
/// `assert_a_tree_moved_away_is_silent`. Through `FileWatcher`: the silence
/// assertion runs on FSEvents (macOS) only; every backend requires the
/// sibling edit.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_to_an_excluded_name_is_silent_on_fsevents_and_a_sibling_edit_arrives() {
    let (_dir, root) = canonical_tempdir();
    let excluded = root.join("node_modules");
    assert_a_tree_moved_away_is_silent(&root, &excluded).await;
}

/// Why: #13721 — off FSEvents `FileWatcher` keeps main's single recursive
/// watch: excluded churn is delivered and no start rescan is sent.
/// What: through `FileWatcher` on a root holding `src/` and `node_modules/`.
/// Off FSEvents: no `Rescan` within [`SILENCE`] of the start, and an event
/// under `node_modules/` arrives within [`WATCH_BUDGET`]. On FSEvents: the
/// start `Rescan` arrives and `node_modules/` stays silent for [`SILENCE`].
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_watcher_off_fsevents_delivers_excluded_churn_and_no_start_rescan() {
    let (_dir, root) = canonical_tempdir();
    fs::create_dir(root.join("src")).expect("src");
    let excluded = root.join("node_modules");
    fs::create_dir(&excluded).expect("node_modules");
    let (_watcher, rx) = start(&root);
    expect_start_rescan_only_when_split(&rx).await;

    let split = splits();
    let leaked = {
        let (excluded, rx) = (excluded.clone(), Arc::clone(&rx));
        let dir = excluded.clone();
        await_watch_condition_within(
            if split { SILENCE } else { WATCH_BUDGET },
            move |generation| {
                fs::write(dir.join(format!("m{generation}.js")), "x\n").expect("write");
            },
            move || {
                let (excluded, rx) = (excluded.clone(), Arc::clone(&rx));
                async move { saw(&rx, |event| is_under(event, &excluded)).await }
            },
        )
        .await
    };
    assert_eq!(
        leaked, !split,
        "excluded churn delivered: {leaked}, split {split}"
    );
}

/// Why: #13721 — off FSEvents nothing is re-armed, so a new top-level
/// directory brings no `Rescan`.
/// What: through `FileWatcher`; after the start, `fresh/new.rs` is re-saved
/// until `Modified(fresh/new.rs)` arrives. Off FSEvents no `Rescan` arrives
/// with it; on FSEvents the re-arm's `Rescan` does.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn file_watcher_off_fsevents_sends_no_rescan_for_a_new_directory() {
    let (_dir, root) = canonical_tempdir();
    fs::create_dir(root.join("src")).expect("src");
    let (_watcher, rx) = start(&root);
    expect_start_rescan_only_when_split(&rx).await;

    let split = splits();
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
                    (seen.0 || !split) && seen.1
                }
            },
        )
        .await
    };
    let (rescan, modified) = *seen.lock().unwrap_or_else(|e| e.into_inner());
    assert!(arrived, "rescan: {rescan}, modified: {modified}");
    assert_eq!(rescan, split, "a Rescan for a new directory, split {split}");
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

/// Why: only a deletion leaves a stale armed entry. FSEvents reports a
/// rename as `RenameMode::Any`, which the poll's per-path `sync_child`
/// handles, and the inotify rename note left with the inotify split (#13721).
/// What: rename-from, rename-any, metadata, content and any-kind modifies of
/// `/r/d` and `/r/d/x.rs` are noted nowhere.
/// Test: this test.
#[test]
fn a_rename_or_modify_of_a_top_level_path_is_not_noted() {
    use notify::event::{DataChange, MetadataKind, ModifyKind, RenameMode};
    let root = PathBuf::from("/r");
    let removals = std::sync::Mutex::new(TopRemovals {
        root: Some(root.clone()),
        ..TopRemovals::default()
    });
    for kind in [
        ModifyKind::Name(RenameMode::From),
        ModifyKind::Name(RenameMode::Any),
        ModifyKind::Metadata(MetadataKind::WriteTime),
        ModifyKind::Metadata(MetadataKind::Any),
        ModifyKind::Data(DataChange::Any),
        ModifyKind::Any,
    ] {
        for path in [root.join("d"), root.join("d").join("x.rs")] {
            note_top_level_removal(
                &removals,
                &Event::new(EventKind::Modify(kind)).add_path(path),
            );
        }
    }
    assert!(
        lock(&removals).removed.is_empty(),
        "a rename or modify was noted as a removal"
    );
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

/// Raw events a directly built `SplitRootWatcher` handed its handler, before
/// any debouncer (#13721).
type Raw = Arc<std::sync::Mutex<Vec<Event>>>;

/// Build `SplitRootWatcher` on `root` with a handler that records each raw
/// event, within the start bound (#13721). No debouncer sits behind it.
fn start_raw(root: &Path) -> (SplitRootWatcher, Raw) {
    let seen: Raw = Arc::default();
    let watcher = start_until_ready("raw split watcher", || {
        let (path, record) = (root.to_path_buf(), Arc::clone(&seen));
        start_bounded(root, WATCHER_START_BOUND, move || {
            let mut watcher = SplitRootWatcher::new(
                move |res: notify::Result<Event>| {
                    if let Ok(event) = res {
                        lock(&record).push(event);
                    }
                },
                notify::Config::default(),
            )?;
            watcher.watch(&path, RecursiveMode::Recursive)?;
            Ok(watcher)
        })
    });
    (watcher, seen)
}

/// Whether any recorded raw event names a path `want` accepts.
fn raw_saw(seen: &Raw, want: impl Fn(&Path) -> bool) -> bool {
    lock(seen)
        .iter()
        .any(|event| event.paths.iter().any(|p| want(p.as_path())))
}

/// Wait, re-saving `path` once per debounce window, for a raw event naming it.
async fn raw_arrives(seen: &Raw, path: &Path) -> bool {
    let (path, seen) = (path.to_path_buf(), Arc::clone(seen));
    let write_to = path.clone();
    await_watch_condition(
        move |generation| {
            fs::write(&write_to, format!("fn w{generation}() {{}}\n")).expect("write");
        },
        move || {
            let (path, seen) = (path.clone(), Arc::clone(&seen));
            async move { raw_saw(&seen, |p| p == path) }
        },
    )
    .await
}

/// Rewrite every file in `files` once per debounce window for [`SILENCE`];
/// report whether any raw event in `seen` named a path `leak` accepts.
async fn raw_leaks_during_churn(
    seen: &Raw,
    files: Vec<PathBuf>,
    leak: impl Fn(&Path) -> bool + Clone + 'static,
) -> bool {
    let seen = Arc::clone(seen);
    await_watch_condition_within(
        SILENCE,
        move |generation| {
            for file in &files {
                fs::write(file, format!("{generation}\n")).expect("churn");
            }
        },
        move || {
            let (seen, leak) = (Arc::clone(&seen), leak.clone());
            async move { raw_saw(&seen, leak) }
        },
    )
    .await
}

/// Why: #13721 point 1 — a root inside a directory another split watcher
/// already OS-watches must not add OS watches of its own; each one is a second
/// fseventsd stream over the same tree.
/// What: a host on `root` arms `src`; a second split watcher on
/// `src/inner`, which holds the directory `lib`, arms nothing, and an edit to
/// `src/inner/lib/x.rs` still reaches the nested watcher's handler.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_nested_in_a_watched_directory_arms_nothing_and_still_gets_events() {
    let (_dir, root) = canonical_tempdir();
    let inner = root.join("src").join("inner");
    fs::create_dir_all(inner.join("lib")).expect("nested dirs");
    let source = inner.join("lib").join("x.rs");
    fs::write(&source, "fn x() {}\n").expect("source");
    let (host, _host_seen) = start_raw(&root);
    let (nested, nested_seen) = start_raw(&inner);

    assert!(
        lock(&host.os).armed.contains(&root.join("src")),
        "the host must arm src"
    );
    let nested_armed = lock(&nested.os).armed.clone();
    assert!(
        nested_armed.is_empty(),
        "the nested root armed its own OS watches: {nested_armed:?}"
    );
    assert!(
        raw_arrives(&nested_seen, &source).await,
        "no event for an edit under the nested root"
    );
}

/// Mark `root` as the Architect's project root the way `tm fleet init` does
/// (#13721): `.trusty-mpm.toml` requesting the `supervisor` profile.
fn mark_architect_root(root: &Path) {
    fs::write(root.join(".trusty-mpm.toml"), "profile = \"supervisor\"\n").expect("marker");
}

/// Why: #13721 point 1 — excluded directories nested inside a watched repo,
/// one level or several below the root, must make no index work.
/// What: a plain root (no Architect marker) holding, one level down, the mix
/// counted on the Studio's watcher roots (`__pycache__`, `node_modules`,
/// `target`), and the same three names three levels down under `pkg/sub`. A
/// split watcher with a recording raw handler and no debouncer: an edit to
/// `src/lib.rs` arrives, and for [`SILENCE`] of churn in all six trees no
/// raw event names a path under any of them.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_excluded_dirs_at_two_depths_never_reach_the_raw_handler() {
    let (_dir, root) = canonical_tempdir();
    let trees: Vec<PathBuf> = [
        "scripts/__pycache__",
        "website/node_modules",
        "crate/target",
        "pkg/sub/__pycache__",
        "pkg/sub/node_modules",
        "pkg/sub/target/debug",
    ]
    .iter()
    .map(|rel| root.join(rel))
    .collect();
    for tree in &trees {
        fs::create_dir_all(tree).expect("nested excluded dir");
    }
    fs::create_dir(root.join("src")).expect("src");
    let churn: Vec<PathBuf> = trees.iter().map(|tree| tree.join("churn.js")).collect();
    for file in &churn {
        fs::write(file, "0\n").expect("churn file");
    }
    let source = root.join("src").join("lib.rs");
    fs::write(&source, "fn lib() {}\n").expect("source");
    let (_watcher, seen) = start_raw(&root);

    assert!(
        raw_arrives(&seen, &source).await,
        "no raw event for the sibling source edit"
    );
    let leaked = raw_leaks_during_churn(&seen, churn, move |p| {
        trees.iter().any(|tree| p.starts_with(tree))
    })
    .await;
    assert!(
        !leaked,
        "a raw event under a nested excluded directory reached the handler"
    );
}

/// Why: #13721 point 2 — the Architect's cache tree, liveness file and
/// statusline cache are rewritten every few seconds and are never source.
/// What: on the split, built directly (`start_split`), over a root marked as
/// the Architect's (`mark_architect_root`): for [`SILENCE`] every round
/// rewrites `local/cache/tasks.db`, `local/meta/sched.alive`,
/// `local/meta/sched.alive.tmp`, `inbox/statusline-usage.json` and
/// `inbox/statusline-usage.json.tmp`; no event names any of them. Then an
/// edit to `src/lib.rs` arrives as `Modified`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn architect_noise_paths_are_dropped_while_a_sibling_edit_arrives() {
    let (_dir, root) = canonical_tempdir();
    mark_architect_root(&root);
    for dir in ["local/cache", "local/meta", "inbox", "src"] {
        fs::create_dir_all(root.join(dir)).expect("dir");
    }
    let noise: Vec<PathBuf> = [
        "local/cache/tasks.db",
        "local/meta/sched.alive",
        "local/meta/sched.alive.tmp",
        "inbox/statusline-usage.json",
        "inbox/statusline-usage.json.tmp",
    ]
    .iter()
    .map(|rel| root.join(rel))
    .collect();
    for file in &noise {
        fs::write(file, "0\n").expect("noise file");
    }
    let source = root.join("src").join("lib.rs");
    fs::write(&source, "fn lib() {}\n").expect("source");
    let (_watcher, rx) = start_split(&root);

    let leaked = {
        let (rx, churn, names) = (Arc::clone(&rx), noise.clone(), noise.clone());
        await_watch_condition_within(
            SILENCE,
            move |generation| {
                for file in &churn {
                    fs::write(file, format!("{generation}\n")).expect("churn");
                }
            },
            move || {
                let (rx, names) = (Arc::clone(&rx), names.clone());
                async move {
                    saw(&rx, |event| match event {
                        WatchEvent::Modified(p) | WatchEvent::Removed(p) => names.contains(p),
                        WatchEvent::Rescan => false,
                    })
                    .await
                }
            },
        )
        .await
    };
    assert!(!leaked, "an event for an Architect noise path arrived");
    assert!(
        modified_arrives(&rx, &source).await,
        "no Modified event for the sibling source edit"
    );
}

/// Why: #13721 point 2 — `local/cache/`, `local/meta/sched.alive*` and
/// `inbox/statusline-usage.json*` are Architect churn only under the
/// Architect's root; in any other repo they may be real source.
/// What: a root whose `.trusty-mpm.toml` requests another profile (an
/// ordinary tm project), with a recording raw handler and no debouncer:
/// edits to `local/cache/c.rs`, `local/meta/sched.alive.rs` and
/// `inbox/statusline-usage.json` each reach the handler.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_root_keeps_its_local_cache_events() {
    let (_dir, root) = canonical_tempdir();
    fs::write(root.join(".trusty-mpm.toml"), "profile = \"pm\"\n").expect("project file");
    for dir in ["local/cache", "local/meta", "inbox"] {
        fs::create_dir_all(root.join(dir)).expect("dir");
    }
    let files: Vec<PathBuf> = [
        "local/cache/c.rs",
        "local/meta/sched.alive.rs",
        "inbox/statusline-usage.json",
    ]
    .iter()
    .map(|rel| root.join(rel))
    .collect();
    for file in &files {
        fs::write(file, "0\n").expect("file");
    }
    let (_watcher, seen) = start_raw(&root);

    for file in &files {
        assert!(
            raw_arrives(&seen, file).await,
            "a plain root got no raw event for {}",
            file.display()
        );
    }
}

/// Why: #13721 point 4 — an exclusion must never drop a sibling that shares a
/// name prefix, nor a root the user configured inside an excluded prefix.
/// What: a host split watcher on an Architect root (`mark_architect_root`)
/// and a second one on `root/local/cache`, both with recording raw handlers.
/// An edit to `local/cache/c.rs` reaches the nested root, which is judged
/// from its own top; for [`SILENCE`] of churn there the host gets no event
/// under `local/cache`; an edit to `local/cache2/k.rs` reaches the host.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_inside_an_excluded_prefix_keeps_its_events_and_siblings_are_kept() {
    let (_dir, root) = canonical_tempdir();
    mark_architect_root(&root);
    let cache = root.join("local").join("cache");
    let sibling_dir = root.join("local").join("cache2");
    fs::create_dir_all(&cache).expect("cache dir");
    fs::create_dir_all(&sibling_dir).expect("sibling dir");
    let in_cache = cache.join("c.rs");
    let sibling = sibling_dir.join("k.rs");
    fs::write(&in_cache, "fn c() {}\n").expect("cache file");
    fs::write(&sibling, "fn k() {}\n").expect("sibling file");
    let (_host, host_seen) = start_raw(&root);
    let (_nested, nested_seen) = start_raw(&cache);

    assert!(
        raw_arrives(&nested_seen, &in_cache).await,
        "the root configured at local/cache got no event for its own file"
    );
    let under_cache = cache.clone();
    let leaked = raw_leaks_during_churn(&host_seen, vec![in_cache], move |p| {
        p.starts_with(&under_cache)
    })
    .await;
    assert!(!leaked, "the host got an event under local/cache");
    assert!(
        raw_arrives(&host_seen, &sibling).await,
        "the host got no event for local/cache2, a sibling with a shared prefix"
    );
}

// #13721: failure paths. A doubtful or failing watcher input must keep events,
// never panic and never hang.

/// Why: #13721 failure path — an event the raw filter empties of paths is
/// dropped, but one that asks for a rescan must survive, or the consumer
/// never reconciles the gap the backend reported.
/// What: `drop_noise` on an all-noise event with and without `Flag::Rescan`,
/// on a path-less event, and with no root yet. Only the unflagged all-noise
/// event is dropped; `tag_rescan` then gives the flagged one the sentinel path
/// the debouncer keys on.
/// Test: this test.
#[test]
fn drop_noise_keeps_a_flagged_event_and_a_pathless_one() {
    let root = Path::new("/r");
    let noise = root.join("a").join("node_modules").join("x.js");
    let plain = Event::new(EventKind::Other).add_path(noise.clone());
    assert!(
        drop_noise(Some(root), false, plain.clone()).is_none(),
        "an all-noise event must be dropped"
    );
    let flagged = plain.clone().set_flag(Flag::Rescan);
    let kept = drop_noise(Some(root), false, flagged).expect("a rescan event must be kept");
    assert!(kept.need_rescan() && kept.paths.is_empty());
    assert_eq!(
        tag_rescan(kept).paths,
        vec![rescan_sentinel_path()],
        "the kept rescan must carry the sentinel"
    );
    let pathless = Event::new(EventKind::Other);
    assert!(drop_noise(Some(root), false, pathless).is_some());
    assert!(drop_noise(None, false, plain).is_some(), "no root yet");
}

/// Whether `seen` holds a flagged rescan event that carries the sentinel path.
fn saw_tagged_rescan(seen: &Raw) -> bool {
    lock(seen)
        .iter()
        .any(|e| e.need_rescan() && e.paths.contains(&rescan_sentinel_path()))
}

/// Why: #13721 failure path — a backend rescan whose every path is noise must
/// still reach a nested root's handler as a rescan.
/// What: a host and a nested root; the host's guest forward gets a flagged
/// event naming only a `node_modules` path under the nested root. The nested
/// handler records a flagged event with the sentinel path.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_all_noise_rescan_event_still_reaches_a_nested_handler() {
    let (_dir, root) = canonical_tempdir();
    let inner = root.join("src").join("inner");
    fs::create_dir_all(inner.join("lib")).expect("nested dirs");
    let (host, _host_seen) = start_raw(&root);
    let (_nested, nested_seen) = start_raw(&inner);
    assert!(!saw_tagged_rescan(&nested_seen), "nothing flagged yet");

    let event = Event::new(EventKind::Other)
        .add_path(inner.join("node_modules").join("x.js"))
        .set_flag(Flag::Rescan);
    forward_to_guests(&host.guests, &event);
    assert!(
        saw_tagged_rescan(&nested_seen),
        "the nested root lost a rescan whose paths were all noise"
    );
}

/// Poison `m` the way a panicking holder would.
fn poison<T: Send>(m: &std::sync::Mutex<T>) {
    std::thread::scope(|s| {
        let held = s.spawn(|| {
            let _guard = m.lock().expect("lock before poison");
            panic!("#13721: poisoning on purpose");
        });
        assert!(held.join().is_err());
    });
    assert!(m.is_poisoned());
}

/// Why: #13721 failure path — the host closing while a nested root is live
/// must not strand or crash the nested root, and the process-wide `LIVE` list
/// must not keep the dead host as a candidate.
/// What: a host and a nested root; the host is dropped. `LIVE` held the host
/// before and holds it no longer after `find_host` prunes; the nested root
/// still gets an edit; a root started later under the same parent finds no
/// host, arms its own directories and gets its edit.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_host_is_pruned_and_a_later_root_under_the_parent_still_works() {
    let (_dir, root) = canonical_tempdir();
    let inner = root.join("src").join("inner");
    let other = root.join("src").join("other");
    fs::create_dir_all(inner.join("lib")).expect("nested dirs");
    fs::create_dir_all(other.join("lib")).expect("later dirs");
    let source = inner.join("lib").join("x.rs");
    let later = other.join("lib").join("y.rs");
    fs::write(&source, "fn x() {}\n").expect("source");
    fs::write(&later, "fn y() {}\n").expect("later source");
    let (host, _host_seen) = start_raw(&root);
    let (_nested, nested_seen) = start_raw(&inner);
    let host_os = Arc::downgrade(&host.os);
    let in_live = |os: &Weak<std::sync::Mutex<OsArm>>| lock(&LIVE).iter().any(|l| l.os.ptr_eq(os));
    assert!(in_live(&host_os), "the live host must be listed");

    drop(host);
    // The nested root keeps the host's OS half alive, so only `closed` prunes.
    assert!(
        host_os.strong_count() > 0,
        "the guest must hold the OS half"
    );
    assert!(find_host(&inner).is_none(), "a closed host is no host");
    assert!(!in_live(&host_os), "LIVE kept the closed host");

    assert!(
        raw_arrives(&nested_seen, &source).await,
        "the guest lost its stream when its host closed"
    );
    let (later_root, later_seen) = start_raw(&other);
    assert!(
        lock(&later_root.os).armed.contains(&other.join("lib")),
        "a root started after the host closed must arm its own directories"
    );
    assert!(
        raw_arrives(&later_seen, &later).await,
        "no event for a root started after the host closed"
    );
}

/// Why: #13721 failure path — `lock` recovers a poisoned mutex; a panic in a
/// holder must not stop later events or later starts.
/// What: the host's guest list is poisoned; an edit under the nested root
/// still arrives. `LIVE` is poisoned; a new root still starts and gets its
/// edit. The poison on `LIVE` is cleared afterwards for the other tests.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_poisoned_guest_list_and_live_list_do_not_stop_events() {
    let (_dir, root) = canonical_tempdir();
    let inner = root.join("src").join("inner");
    let other = root.join("docs");
    fs::create_dir_all(inner.join("lib")).expect("nested dirs");
    fs::create_dir_all(&other).expect("later dir");
    let source = inner.join("lib").join("x.rs");
    let later = other.join("y.rs");
    fs::write(&source, "fn x() {}\n").expect("source");
    fs::write(&later, "fn y() {}\n").expect("later source");
    let (host, _host_seen) = start_raw(&root);
    let (_nested, nested_seen) = start_raw(&inner);

    poison(&host.guests);
    assert!(
        raw_arrives(&nested_seen, &source).await,
        "a poisoned guest list stopped the nested root's events"
    );
    poison(&LIVE);
    let (_second, second_seen) = start_raw(&other);
    let delivered = raw_arrives(&second_seen, &later).await;
    LIVE.clear_poison();
    assert!(
        delivered,
        "a poisoned LIVE list stopped a later root's events"
    );
}
