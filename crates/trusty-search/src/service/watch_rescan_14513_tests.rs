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
use crate::service::watch_loop::handle_modified;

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
