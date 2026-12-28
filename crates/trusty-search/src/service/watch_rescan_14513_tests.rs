//! #14513: a file that cannot be read ends its rescan retries after a bounded
//! number of passes, and its content is indexed once it can be read.
//!
//! Why: one such file made the watch rescan of its index repeat for good, each
//! pass reading and hashing the whole tree.
//! What: production passes over a real redb corpus, driven by the watch loop's
//! own steps. The waits between passes run on a paused clock.
//! Test: `cargo test -p trusty-search --lib -- watch_rescan_14513_tests`.

use super::watch_rescan_14269_tests::{Fx, A, A_EDITED, B};
use super::*;

use std::time::Duration;

use tokio::sync::Semaphore;

use crate::core::bounded_io::with_test_read_bounds;
use crate::core::extract::ReadFailure;
use crate::service::watch_loop::{handle_modified, spawn_watch_loop_for_root};

/// More passes than any bound under test, so an endless retry is seen as one.
const ENDLESS: usize = 40;

/// Run the watch loop's `Rescan` steps until no retry is owed, at most
/// [`ENDLESS`] passes. Each armed timer fires on a paused clock.
async fn passes_until_settled(fx: &Fx) -> Vec<RescanStats> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let gate = RescanGate::new(tx);
    let mut passes = Vec::new();
    let mut failures = 0;
    while passes.len() < ENDLESS {
        let pass = fx.rescan().await.expect("pass");
        passes.push(pass);
        let RescanFollowUp::Retry { attempt } = rescan_follow_up(Ok(&pass), failures) else {
            break;
        };
        failures = attempt;
        tokio::time::pause();
        gate.arm_retry(attempt);
        let fired = rx.recv().await;
        tokio::time::resume();
        assert_eq!(fired, Some(WatchEvent::Rescan), "the retry did not fire");
    }
    passes
}

/// Run `fut` with every read timing out: no read slot is ever free.
async fn with_no_read_slot<F: std::future::Future>(fut: F) -> F::Output {
    let none = Arc::new(Semaphore::new(0));
    with_test_read_bounds(none, Duration::from_millis(10), fut).await
}

/// Why: the defect. Red before the fix: every pass asks for one more.
/// What: a source that is not UTF-8 and a PDF that does not parse.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_that_can_never_be_read_ends_the_retries() {
    for name in ["bad.rs", "bad.pdf"] {
        let fx = Fx::new().await;
        fx.write("a.rs", A);
        write_unreadable_source(&fx.root, name);
        let passes = passes_until_settled(&fx).await;
        assert_eq!(passes.len(), 1, "{name}: passes run");
        assert_eq!(passes[0].files_unreadable, 1, "{name}: {passes:?}");
        assert_eq!(passes[0].files_reindexed, 1, "{name}: {passes:?}");
    }
}

/// Why: a failure called passing may never pass, and it must end too. Red
/// before the fix.
/// What: one first read and eight retries.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_read_that_always_times_out_is_retried_a_bounded_number_of_times() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    let passes = with_no_read_slot(passes_until_settled(&fx)).await;
    assert_eq!(passes.len(), 9, "passes run");
    assert!(passes.iter().all(|p| p.files_unreadable == 1), "{passes:?}");
}

/// Why: a failure that passes is retried as before. Green before the fix.
/// What: three passes with no free read slot, then one with a free slot.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_read_that_times_out_for_a_while_is_retried_until_it_passes() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    for failures in 0..3 {
        let pass = with_no_read_slot(fx.rescan()).await.expect("pass");
        assert_eq!(
            rescan_follow_up(Ok(&pass), failures),
            RescanFollowUp::Retry {
                attempt: failures + 1
            },
            "{pass:?}"
        );
    }
    let passes = passes_until_settled(&fx).await;
    assert_eq!(passes.len(), 1, "{passes:?}");
    assert_eq!(passes[0].files_reindexed, 1, "{passes:?}");
    assert!(fx.durable_text("a.rs").contains("alpha"));
}

/// Why: a permission change alone must bring the file back, by the event it
/// sends or by the next start. Red before the fix: the retries never end.
/// What: skipped for a user who bypasses permissions (root).
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn a_permission_change_alone_brings_the_file_back() {
    use std::os::unix::fs::PermissionsExt;
    for by_event in [true, false] {
        let mut fx = Fx::new().await;
        fx.write("a.rs", A);
        let path = fx.root.join("a.rs");
        let set = |mode: u32| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        };
        set(0o000);
        if std::fs::read(&path).is_ok() {
            eprintln!("skipped: this user bypasses file permissions");
            return;
        }
        let passes = passes_until_settled(&fx).await;
        assert_eq!(passes.len(), 1, "by_event={by_event}: passes run");
        assert_eq!(fx.durable_text("a.rs"), "");

        set(0o644);
        if by_event {
            handle_modified(&path, &fx.id, &fx.root, &fx.root, &fx.indexer, &fx.tracker).await;
        } else {
            fx.restart().await;
            fx.rescan().await.expect("the pass of the next start");
        }
        let text = fx.durable_text("a.rs");
        assert!(text.contains("alpha"), "by_event={by_event}: {text:?}");
    }
}

/// Why: one bad file must not hold back the others, and what the index held
/// for it before stays. Red before the fix: the retries never end.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn one_bad_file_leaves_the_other_file_in_sync() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    fx.write("bad.rs", B);
    fx.rescan().await.expect("first pass");

    fx.write("a.rs", A_EDITED);
    write_unreadable_source(&fx.root, "bad.rs");
    let passes = passes_until_settled(&fx).await;
    assert_eq!(passes.len(), 1, "passes run");
    assert_eq!(passes[0].files_reindexed, 1, "{passes:?}");
    assert!(fx.durable_text("a.rs").contains("{ 2 }"), "the edit");
    assert!(fx.durable_text("bad.rs").contains("beta"), "the old rows");
}

/// Why: a pass that still owes something else must stay owed beside a file it
/// no longer retries. Green before the fix.
/// What: a stored file whose folder is now a link loop, so its stat proves
/// nothing.
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn an_unproven_deletion_is_retried_beside_an_unreadable_file() {
    let fx = Fx::new().await;
    let dir = fx.root.join("src");
    std::fs::create_dir(&dir).expect("mkdir");
    fx.write("src/x.rs", A);
    fx.rescan().await.expect("first pass");
    write_unreadable_source(&fx.root, "bad.rs");
    std::fs::remove_dir_all(&dir).expect("remove src");
    std::os::unix::fs::symlink("src", &dir).expect("link loop");
    let pass = fx.rescan().await.expect("pass");
    assert_eq!(pass.files_unreadable, 2, "{pass:?}");
    assert_eq!(
        rescan_follow_up(Ok(&pass), 0),
        RescanFollowUp::Retry { attempt: 1 },
        "{pass:?}"
    );
}

/// Why: a read that never returns keeps its slot, and there are 32 for the
/// whole daemon. Red before the fix: each pass takes one more.
/// What: the file becomes a FIFO with no writer after each pass's listing, so
/// its read blocks. The readers are released before anything is asserted.
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn a_stuck_read_takes_one_slot_however_often_it_is_retried() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    const SLOTS: usize = 4;
    let fx = Fx::new().await;
    let fifo = fx.root.with_file_name("fifo");
    let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("no NUL");
    // SAFETY: NUL-terminated path in a private temp dir; creates the node.
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());

    let stuck = fx.root.join("stuck.rs");
    let roots = [WatchedRoot::from_pair(&fx.root, &fx.root)];
    let slots = Arc::new(Semaphore::new(SLOTS));
    let mut passes = Vec::new();
    for _ in 0..3 {
        fx.write("stuck.rs", A);
        let listed = || {
            std::fs::remove_file(&stuck).expect("remove");
            std::fs::hard_link(&fifo, &stuck).expect("link the FIFO");
            Ok(())
        };
        let pass = reconcile_listed(&fx.id, &roots, &fx.indexer, &fx.tracker, None, listed);
        let bounded =
            with_test_read_bounds(Arc::clone(&slots), Duration::from_millis(100), pass).await;
        passes.push(bounded.map(|p| p.files_unreadable));
        std::fs::remove_file(&stuck).expect("remove the link");
    }
    let taken = SLOTS - slots.available_permits();
    let released =
        crate::core::corpus::test_support::real_wait_until(Duration::from_secs(5), || {
            let writer = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo);
            drop(writer);
            std::future::ready(slots.available_permits() == SLOTS)
        })
        .await;
    assert!(released, "a reader is still blocked");
    assert!(passes.iter().all(|p| matches!(p, Ok(1))), "{passes:?}");
    assert_eq!(taken, 1, "read slots taken by one stuck file");
}

/// Collects the log lines written on this thread.
#[derive(Clone, Default)]
struct Capture(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Why: the log must name the file, and only once for as long as its state is
/// the same. Red before the fix: no line at the default level names it.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_unreadable_file_is_named_once_in_the_log() {
    let fx = Fx::new().await;
    write_unreadable_source(&fx.root, "bad.rs");
    let log = Capture::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    for _ in 0..3 {
        fx.rescan().await.expect("pass");
    }
    drop(guard);
    let bytes = log.0.lock().expect("capture lock").clone();
    let text = String::from_utf8_lossy(&bytes);
    let named = text.lines().filter(|l| l.contains("bad.rs")).count();
    assert_eq!(named, 1, "lines that name the file:\n{text}");
}

/// Two roots of one index: `fx.root`, which a real watch loop serves, and
/// `other`, which has no watch, as a refused network root has none. So nothing
/// but the loop's own timer can find a change under `other`.
struct Two {
    fx: Fx,
    other: std::path::PathBuf,
    table: Vec<WatchedRoot>,
    feed: crate::core::file_events::SharedFileEventFeed,
}

impl Two {
    async fn new() -> Self {
        let fx = Fx::new().await;
        let other = fx.root.with_file_name("other");
        std::fs::create_dir(&other).expect("mkdir");
        fx.write("a.rs", A);
        std::fs::write(other.join("start.rs"), A).expect("write");
        Self {
            table: WatchedRoot::table(&fx.root, std::slice::from_ref(&other)),
            fx,
            other,
            feed: Arc::new(crate::core::file_events::FileEventFeed::new()),
        }
    }

    async fn pass(&self) -> RescanStats {
        let (fx, table) = (&self.fx, &self.table);
        reconcile_with_policy(&fx.id, table, &fx.indexer, &fx.tracker, None)
            .await
            .expect("pass")
    }

    /// The text redb holds for `name` under `other`.
    fn text(&self, name: &str) -> String {
        let key = self.table[1].corpus_path(&self.other.join(name));
        self.fx.durable_text(&key)
    }

    /// Start the loop of `fx.root` and wait for the end of its start rescan.
    async fn watch(&self) -> crate::service::watch_loop::WatcherTask {
        std::fs::write(self.other.join("start.rs"), A_EDITED).expect("write");
        let fx = &self.fx;
        let task = crate::service::watch_test_support::start_until_ready("watch loop", || {
            spawn_watch_loop_for_root(
                self.table[0].clone(),
                self.table.clone(),
                fx.id.clone(),
                Arc::clone(&fx.indexer),
                fx.tracker.clone(),
                Arc::clone(&self.feed),
                None,
            )
        });
        let permits = crate::service::reindex::index_semaphore(&fx.id);
        let done =
            crate::core::corpus::test_support::real_wait_until(Duration::from_secs(30), || {
                let done = self.text("start.rs").contains("{ 2 }");
                std::future::ready(done && permits.available_permits() > 0)
            })
            .await;
        assert!(done, "the start rescan did not end");
        task
    }

    /// Let up to 20 minutes pass on a paused clock until `cond` holds.
    async fn within_20_minutes(&self, cond: impl Fn() -> bool) -> bool {
        tokio::time::pause();
        let mut held = cond();
        for _ in 0..120 {
            if held {
                break;
            }
            tokio::time::sleep(Duration::from_secs(10)).await;
            held = cond();
        }
        tokio::time::resume();
        held
    }

    async fn rescans(&self) -> usize {
        let (rows, _live) = self.feed.subscribe_with_replay().await;
        let kind = crate::core::file_events::FileEventKind::Rescan;
        rows.iter().filter(|row| row.kind == kind).count()
    }
}

/// Why: a volume can stall for longer than the retries last. Its files must
/// come back by themselves. Red before the fix: nothing looks at them again.
/// What: three files given up as passing, and readable since.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn files_given_up_on_a_stalled_volume_come_back_by_themselves() {
    let two = Two::new().await;
    two.pass().await;
    let _task = two.watch().await;
    let names = ["s0.rs", "s1.rs", "s2.rs"];
    let stalled = ReadFailure::Transient("timed out".to_string());
    tokio::time::pause();
    for _ in 0..9 {
        for name in names {
            let abs = two.other.join(name);
            let key = std::path::PathBuf::from(two.table[1].corpus_path(&abs));
            let list = two.fx.tracker.unreadable();
            list.failed(&two.fx.id, &key, &abs, &stalled, None);
        }
        tokio::time::sleep(Duration::from_secs(6)).await;
    }
    tokio::time::resume();
    for name in names {
        std::fs::write(two.other.join(name), A).expect("write");
    }
    let all = || names.iter().all(|name| two.text(name).contains("alpha"));
    assert!(
        two.within_20_minutes(all).await,
        "assertion: a file stayed given up"
    );
    assert_eq!(two.fx.tracker.unreadable().count(), 0, "still listed");
}

/// Why: a file can become readable between its failed read and the first look
/// at it, which then sees nothing change. Red before the fix.
/// What: a listed file that is readable and never changes, so no event names it.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_file_readable_before_the_first_look_is_read_again() {
    let two = Two::new().await;
    two.pass().await;
    let _task = two.watch().await;
    let list = two.fx.tracker.unreadable();
    assert_eq!(list.count(), 0, "precondition");
    let denied = ReadFailure::Permanent("permission denied".to_string());
    let (key, abs) = (Path::new("a.rs"), two.fx.root.join("a.rs"));
    list.failed(&two.fx.id, key, &abs, &denied, None);
    let gone = two.within_20_minutes(|| list.count() == 0).await;
    assert!(gone, "assertion: the file was not read again");
}

/// Why: one loop's rescans cover every root, also one with no watch. Such a
/// root's file must come back too. Red before the fix: no loop takes it.
/// What: skipped for a user who bypasses permissions (root).
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn a_file_of_a_root_without_a_watch_comes_back_after_a_chmod() {
    use std::os::unix::fs::PermissionsExt;
    let two = Two::new().await;
    let path = two.other.join("locked.rs");
    std::fs::write(&path, B).expect("write");
    let set = |mode: u32| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    set(0o000);
    if std::fs::read(&path).is_ok() {
        eprintln!("skipped: this user bypasses file permissions");
        return;
    }
    two.pass().await;
    let _task = two.watch().await;
    assert_eq!(two.fx.tracker.unreadable().count(), 1, "listed");
    set(0o644);
    let back = || two.text("locked.rs").contains("beta");
    assert!(
        two.within_20_minutes(back).await,
        "assertion: the file stayed away"
    );
}

/// Why: a stored file in a folder without permission repeated the rescan of
/// the whole tree every five minutes for good. Red before the fix.
/// What: the loop runs no rescan while the folder is closed, and one after it
/// opens; that one applies the delete and finds the new file. Skipped for a
/// user who bypasses permissions (root).
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn a_closed_folder_ends_the_retries_and_is_picked_up_once_it_opens() {
    use std::os::unix::fs::PermissionsExt;
    let two = Two::new().await;
    let dir = two.other.join("src");
    std::fs::create_dir(&dir).expect("mkdir");
    std::fs::write(dir.join("x.rs"), A).expect("write");
    two.pass().await;
    std::fs::remove_file(dir.join("x.rs")).expect("delete");
    std::fs::write(dir.join("y.rs"), B).expect("write");
    let set = |mode: u32| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    set(0o000);
    if std::fs::read_dir(&dir).is_ok() {
        eprintln!("skipped: this user bypasses directory permissions");
        return;
    }
    let task = two.watch().await;
    let before = two.rescans().await;
    two.within_20_minutes(|| false).await;
    let more = two.rescans().await - before;
    let kept = two.text("src/x.rs");
    set(0o755);
    let back = || two.text("src/y.rs").contains("beta") && two.text("src/x.rs").is_empty();
    let opened = two.within_20_minutes(back).await;
    drop(task);
    assert!(
        more <= 1,
        "assertion: {more} rescans while the folder was closed"
    );
    assert!(
        kept.contains("alpha"),
        "assertion: the stored file must stay"
    );
    assert!(opened, "assertion: the folder was not picked up");
}

/// Why: each save of a file that cannot be read for now asked for a rescan of
/// the whole tree, for as long as the saves went on. Red before the fix.
/// What: a save every five minutes, and the loop's own steps for each rescan.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn repeated_saves_of_a_busy_file_cause_a_bounded_number_of_rescans() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    let path = fx.root.join("a.rs");
    let registry = crate::core::registry::IndexRegistry::new();
    registry.register(crate::core::registry::IndexHandle::bare(
        fx.id.clone(),
        Arc::clone(&fx.indexer),
        fx.root.clone(),
    ));
    let watched = WatchedRoot::from_pair(&fx.root, &fx.root);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<WatchEvent>();
    let gate = RescanGate::new(tx);
    let mut passes = 0;
    let mut failures = 0;
    tokio::time::pause();
    with_no_read_slot(async {
        for _ in 0..ENDLESS {
            crate::service::index_admission::apply_modified(
                &registry,
                &fx.id,
                &path,
                &watched,
                &fx.indexer,
                &fx.tracker,
                Some(&gate),
            )
            .await;
            tokio::time::sleep(Duration::from_secs(301)).await;
            while rx.try_recv().is_ok() {
                gate.disarm();
                let pass = fx.rescan().await.expect("pass");
                passes += 1;
                failures = match rescan_follow_up(Ok(&pass), failures) {
                    RescanFollowUp::InSync => 0,
                    RescanFollowUp::Retry { attempt } => {
                        gate.arm_retry(attempt);
                        attempt
                    }
                };
            }
        }
    })
    .await;
    assert_eq!(passes, 9, "rescans for {ENDLESS} saves");
}

/// Why: each root's start asks for a rescan of every root, so an index with
/// many roots used up a file's retries within seconds. Red before the fix.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn rescans_in_quick_succession_do_not_use_up_the_retries() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    tokio::time::pause();
    let mut last = RescanStats::default();
    for _ in 0..20 {
        last = with_no_read_slot(fx.rescan()).await.expect("pass");
    }
    assert_eq!(
        rescan_follow_up(Ok(&last), 0),
        RescanFollowUp::Retry { attempt: 1 },
        "{last:?}"
    );
}

/// Why: another loop's save can fail while a rescan runs, and the end of that
/// rescan must not forget it. Red before the fix.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_save_that_fails_during_a_rescan_stays_listed() {
    let fx = Fx::new().await;
    fx.write("a.rs", A);
    let roots = [WatchedRoot::from_pair(&fx.root, &fx.root)];
    let list = fx.tracker.unreadable();
    let failure = ReadFailure::Permanent("permission denied".to_string());
    let save = || {
        let (key, abs) = (Path::new("late.rs"), fx.root.join("late.rs"));
        list.failed(&fx.id, key, &abs, &failure, None);
        Ok(())
    };
    let pass = reconcile_listed(&fx.id, &roots, &fx.indexer, &fx.tracker, None, save).await;
    assert!(pass.is_ok(), "{pass:?}");
    assert_eq!(list.count(), 1, "the failed save was forgotten");
}

/// Hard links of one FIFO with no writer, listed as unreadable: each read of
/// one blocks and holds a slot until [`Stuck::release`].
#[cfg(unix)]
struct Stuck {
    fx: Fx,
    fifo: std::path::PathBuf,
    slots: Arc<Semaphore>,
}

#[cfg(unix)]
impl Stuck {
    const SLOTS: usize = 4;

    async fn new(names: &[&str], failure: &ReadFailure) -> Self {
        use std::os::unix::ffi::OsStrExt;
        let fx = Fx::new().await;
        let fifo = fx.root.with_file_name("fifo");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("no NUL");
        // SAFETY: NUL-terminated path in a private temp dir; creates the node.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo: {}", std::io::Error::last_os_error());
        for name in names {
            let abs = fx.root.join(name);
            std::fs::hard_link(&fifo, &abs).expect("link the FIFO");
            let list = fx.tracker.unreadable();
            list.failed(&fx.id, Path::new(name), &abs, failure, None);
        }
        let slots = Arc::new(Semaphore::new(Self::SLOTS));
        Self { fx, fifo, slots }
    }

    /// Run `probes` probes at once; answers the slots taken so far.
    async fn probe(&self, probes: usize) -> usize {
        let roots = [WatchedRoot::from_pair(&self.fx.root, &self.fx.root)];
        let list = self.fx.tracker.unreadable();
        let all = (0..probes).map(|_| list.probe(&self.fx.id, None, &roots));
        let all = futures::future::join_all(all);
        let slots = Arc::clone(&self.slots);
        with_test_read_bounds(slots, Duration::from_millis(100), all).await;
        Self::SLOTS - self.slots.available_permits()
    }

    /// Let every blocked reader go; `false` when one stays.
    async fn release(&self) -> bool {
        use std::os::unix::fs::OpenOptionsExt;
        crate::core::corpus::test_support::real_wait_until(Duration::from_secs(5), || {
            let writer = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&self.fifo);
            drop(writer);
            std::future::ready(self.slots.available_permits() == Self::SLOTS)
        })
        .await
    }
}

/// Why: each root's loop probes, so an index with many roots read one stuck
/// file once per root and filled the 32 slots. Red before the fix: two slots.
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn two_probes_at_once_take_one_slot_for_a_stuck_file() {
    let stalled = ReadFailure::Transient("timed out".to_string());
    let stuck = Stuck::new(&["stuck.rs"], &stalled).await;
    let at_once = stuck.probe(2).await;
    let later = stuck.probe(1).await;
    let released = stuck.release().await;
    let again = stuck.probe(1).await;
    let count = stuck.fx.tracker.unreadable().count();
    let released = released && stuck.release().await;
    assert_eq!(at_once, 1, "read slots taken by two probes at once");
    assert_eq!(later, 1, "read slots after a third probe");
    assert_eq!(
        (again, count),
        (1, 1),
        "a probe after the end of the others"
    );
    assert!(released, "assertion: a reader is still blocked");
}

/// Why: a stalled volume must cost a probe one read, also for files whose
/// failure could not pass before. Red before the fix: two slots.
/// What: two changed files that hang; the second one's change is not lost, so
/// the next probe reads it.
/// Test: this test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn a_probe_stops_at_the_first_changed_file_that_hangs() {
    let denied = ReadFailure::Permanent("permission denied".to_string());
    let stuck = Stuck::new(&["one.rs", "two.rs"], &denied).await;
    let first = stuck.probe(1).await;
    let second = stuck.probe(1).await;
    let released = stuck.release().await;
    assert_eq!(first, 1, "read slots taken by the first probe");
    assert_eq!(second, 2, "the second changed file was not read later");
    assert!(released, "assertion: a reader is still blocked");
}
