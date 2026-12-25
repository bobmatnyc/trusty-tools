//! Tests for the `ta` result ledger (#13316 S1).
//!
//! Why: the ledger is what makes a retry post once; a lost row, a misread
//! log, a swapped lock or an unbounded wait would let a key post twice or
//! hang the route.
//! What: [`ResultLedger`] and [`settle`] over a hermetic temp dir.
//! Test: this is the test module.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::{
    KeyState, LEDGER_VERSION, LedgerError, LedgerRow, LedgerSession, MAX_LEDGER_BYTES,
    ResultLedger, RowState, settle,
};

fn row(key: &str, state: RowState) -> LedgerRow {
    LedgerRow {
        v: LEDGER_VERSION,
        caller: "ta".into(),
        key: key.into(),
        hash: "0".repeat(64),
        marker: "[R-000000000000]".into(),
        state,
        route: Some("owner".into()),
        channel: None,
        ts: None,
        code: None,
        at: "2026-12-11T00:00:00.000Z".into(),
    }
}

fn ledger() -> (tempfile::TempDir, ResultLedger, PathBuf) {
    let tmp = crate::test_support::hermetic_temp_dir();
    let path = tmp.path().join("channels").join("results.jsonl");
    (tmp, ResultLedger::at(&path), path)
}

/// Make a FIFO at `path`.
fn mkfifo(path: &Path) {
    let c = CString::new(path.as_os_str().as_bytes()).expect("path has no NUL");
    // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
    let rc = unsafe { libc::mkfifo(c.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo {}", path.display());
}

fn states(s: &impl LedgerSession, key: &str) -> Vec<RowState> {
    s.history("ta", key).iter().map(|r| r.state).collect()
}

/// Every row per `(caller, key)` is kept in order, across sessions (a
/// restart).
#[test]
fn a_session_replays_every_row_per_key() {
    let (_tmp, ledger, _) = ledger();
    {
        let mut s = ledger.session().expect("session");
        assert!(s.history("ta", "a").is_empty());
        s.append(&row("a", RowState::Pending)).expect("append");
        s.append(&row("b", RowState::Pending)).expect("append");
        s.append(&row("a", RowState::Posted)).expect("append");
    }
    let s = ledger.session().expect("reopen");
    assert_eq!(states(&s, "a"), [RowState::Pending, RowState::Posted]);
    assert_eq!(states(&s, "b"), [RowState::Pending]);
    assert!(s.history("other", "a").is_empty(), "keyed by caller too");
}

/// 🔴 #13316 critic D7z: only the daemon's own `pending` -> outcome shape
/// reopens a key; a `posted` row is final; a stray `rejected` row is inert.
#[test]
fn settle_honours_only_the_daemons_row_shape() {
    use RowState::{Pending as P, Posted as D, Rejected as R, Unknown as U};
    let rows = |s: &[RowState]| s.iter().map(|st| row("k", *st)).collect::<Vec<_>>();
    let cases: [(&[RowState], &str); 12] = [
        (&[], "fresh"),
        (&[P], "unresolved"),
        (&[P, R], "reopened"),
        (&[P, R, P], "unresolved"),
        (&[P, R, P, R], "reopened"),
        (&[P, D], "posted"),
        (&[P, D, R], "posted"),
        (&[D, P, R], "posted"),
        (&[P, U], "unresolved"),
        (&[P, U, R], "unresolved"),
        (&[R], "fresh"),
        (&[P, P, R], "unresolved"),
    ];
    for (shape, want) in cases {
        let got = match settle(&rows(shape)) {
            KeyState::Fresh => "fresh",
            KeyState::Reopened => "reopened",
            KeyState::Posted(_) => "posted",
            KeyState::Unresolved => "unresolved",
        };
        assert_eq!(got, want, "{shape:?}");
    }
}

/// A complete line that does not decode fails the session: fail closed.
#[test]
fn a_corrupt_middle_line_fails_closed() {
    let (_tmp, ledger, path) = ledger();
    ledger
        .session()
        .expect("create")
        .append(&row("a", RowState::Posted))
        .expect("append");
    let mut text = std::fs::read_to_string(&path).expect("read");
    text.push_str("not json\n");
    std::fs::write(&path, text).expect("write");
    assert!(matches!(
        ledger.session(),
        Err(LedgerError::Corrupt { line: 2, .. })
    ));
}

/// An unterminated tail is a torn write: cut, and the rows before it stand.
#[test]
fn a_torn_tail_is_cut() {
    let (_tmp, ledger, path) = ledger();
    ledger
        .session()
        .expect("create")
        .append(&row("a", RowState::Pending))
        .expect("append");
    let mut text = std::fs::read_to_string(&path).expect("read");
    let whole = text.len();
    text.push_str(r#"{"v":1,"caller":"ta","#);
    std::fs::write(&path, text).expect("write");
    let mut s = ledger.session().expect("opens");
    assert_eq!(states(&s, "a"), [RowState::Pending]);
    assert_eq!(
        std::fs::metadata(&path).expect("meta").len() as usize,
        whole
    );
    s.append(&row("a", RowState::Unknown))
        .expect("append after the cut");
    drop(s);
    let s = ledger.session().expect("reopen");
    assert_eq!(states(&s, "a"), [RowState::Pending, RowState::Unknown]);
}

/// The log and its lock are private to the user.
#[test]
fn the_log_is_0600() {
    let (tmp, ledger, _) = ledger();
    drop(ledger.session().expect("create"));
    for name in ["results.jsonl", "results.jsonl.lock"] {
        let mode = std::fs::metadata(tmp.path().join("channels").join(name))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

/// A second session waits for the first, then sees the row the first
/// appended, so two retries of one key cannot both decide "not yet posted".
#[test]
fn a_second_session_waits_for_the_first() {
    let (_tmp, ledger, _) = ledger();
    let mut first = ledger.session().expect("first");
    first.append(&row("k", RowState::Pending)).expect("pending");
    let second = ledger.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let s = second.session().expect("second");
        tx.send(states(&s, "k")).expect("send");
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the second session must wait while the first holds the lock"
    );
    first.append(&row("k", RowState::Posted)).expect("posted");
    drop(first);
    let seen = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("the second session proceeds once the first drops");
    assert_eq!(seen, [RowState::Pending, RowState::Posted]);
    handle.join().expect("join");
}

/// 🔴 #13316 critic: a held lock refuses within the wait, never hangs.
#[test]
fn a_held_lock_times_out_instead_of_hanging() {
    let (_tmp, ledger, _) = ledger();
    let _held = ledger.session().expect("first");
    let short = ledger.clone().with_lock_wait(Duration::from_millis(200));
    let started = Instant::now();
    let got = short.session();
    assert!(
        matches!(got, Err(LedgerError::LockTimeout { .. })),
        "{got:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5), "bounded");
}

/// 🔴 #13316 critic: a log over the cap is refused before it is read.
#[test]
fn an_oversized_log_is_refused_unread() {
    let (_tmp, ledger, path) = ledger();
    drop(ledger.session().expect("create"));
    // A sparse file: the cap is checked on the size, nothing is read.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .and_then(|f| f.set_len(MAX_LEDGER_BYTES + 1))
        .expect("grow");
    assert!(matches!(
        ledger.session(),
        Err(LedgerError::TooLarge { .. })
    ));
}

/// 🔴 #13316 critic: a symlink or a FIFO at the log or the lock is refused.
#[test]
fn a_symlink_or_fifo_at_either_path_is_refused() {
    for name in ["results.jsonl", "results.jsonl.lock"] {
        for fifo in [false, true] {
            let (tmp, ledger, _) = ledger();
            let dir = tmp.path().join("channels");
            std::fs::create_dir_all(&dir).expect("dir");
            let at = dir.join(name);
            if fifo {
                mkfifo(&at);
            } else {
                let target = tmp.path().join("elsewhere");
                std::fs::write(&target, "").expect("target");
                std::os::unix::fs::symlink(&target, &at).expect("symlink");
            }
            let got = ledger.with_lock_wait(Duration::from_millis(200)).session();
            assert!(
                matches!(got, Err(LedgerError::Io { .. })),
                "{name} fifo={fifo}: {got:?}"
            );
        }
    }
}

/// 🔴 #13316 critic D7z (d): a holder whose lock or log was unlinked or
/// replaced fails its next append closed, so it records nothing and its
/// caller posts nothing; a new session takes the new lock.
#[test]
fn a_swapped_lock_or_log_fails_the_holder_closed() {
    for name in ["results.jsonl.lock", "results.jsonl"] {
        let (tmp, ledger, _) = ledger();
        let mut held = ledger.session().expect("first");
        let at = tmp.path().join("channels").join(name);
        std::fs::remove_file(&at).expect("unlink");
        let err = held
            .append(&row("k", RowState::Pending))
            .expect_err("refused");
        assert!(err.contains("no longer the file"), "{name}: {err}");
        drop(held);
        let mut fresh = ledger.session().expect("a new session");
        fresh.append(&row("k", RowState::Pending)).expect("append");
    }
}
