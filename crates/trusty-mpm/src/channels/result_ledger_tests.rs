//! Tests for the `ta` result ledger (#13316 S1).
//!
//! Why: the ledger is what makes a retry post once; a lost row or a
//! misread log would let a key post twice.
//! What: [`ResultLedger`] over a hermetic temp dir.
//! Test: this is the test module.

use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use super::{LEDGER_VERSION, LedgerError, LedgerRow, LedgerSession, ResultLedger, RowState};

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

fn ledger() -> (tempfile::TempDir, ResultLedger) {
    let tmp = crate::test_support::hermetic_temp_dir();
    let path = tmp.path().join("channels").join("results.jsonl");
    (tmp, ResultLedger::at(path))
}

/// The last row per `(caller, key)` wins, across sessions (a restart).
#[test]
fn a_session_replays_the_last_row_per_key() {
    let (_tmp, ledger) = ledger();
    {
        let mut s = ledger.session().expect("session");
        assert!(s.latest("ta", "a").is_none());
        s.append(&row("a", RowState::Pending)).expect("append");
        s.append(&row("b", RowState::Pending)).expect("append");
        s.append(&row("a", RowState::Posted)).expect("append");
        assert_eq!(s.latest("ta", "a").map(|r| r.state), Some(RowState::Posted));
    }
    let s = ledger.session().expect("reopen");
    assert_eq!(s.latest("ta", "a").map(|r| r.state), Some(RowState::Posted));
    assert_eq!(
        s.latest("ta", "b").map(|r| r.state),
        Some(RowState::Pending)
    );
    assert!(s.latest("other", "a").is_none(), "keyed by caller too");
}

/// A complete line that does not decode fails the session: fail closed.
#[test]
fn a_corrupt_middle_line_fails_closed() {
    let (tmp, ledger) = ledger();
    ledger
        .session()
        .expect("create")
        .append(&row("a", RowState::Posted))
        .expect("append");
    let path = tmp.path().join("channels").join("results.jsonl");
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
    let (tmp, ledger) = ledger();
    ledger
        .session()
        .expect("create")
        .append(&row("a", RowState::Pending))
        .expect("append");
    let path = tmp.path().join("channels").join("results.jsonl");
    let mut text = std::fs::read_to_string(&path).expect("read");
    let whole = text.len();
    text.push_str(r#"{"v":1,"caller":"ta","#);
    std::fs::write(&path, text).expect("write");
    let mut s = ledger.session().expect("opens");
    assert_eq!(
        s.latest("ta", "a").map(|r| r.state),
        Some(RowState::Pending)
    );
    assert_eq!(
        std::fs::metadata(&path).expect("meta").len() as usize,
        whole
    );
    s.append(&row("a", RowState::Unknown))
        .expect("append after the cut");
    drop(s);
    let s = ledger.session().expect("reopen");
    assert_eq!(
        s.latest("ta", "a").map(|r| r.state),
        Some(RowState::Unknown)
    );
}

/// The log and its lock are private to the user.
#[test]
fn the_log_is_0600() {
    let (tmp, ledger) = ledger();
    drop(ledger.session().expect("create"));
    for name in ["results.jsonl", "results.jsonl.lock"] {
        let mode = std::fs::metadata(tmp.path().join("channels").join(name))
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
}

/// A second session waits for the first, so two retries of one key cannot
/// both decide "not yet posted".
#[test]
fn a_second_session_waits_for_the_first() {
    let (_tmp, ledger) = ledger();
    let first = ledger.session().expect("first");
    let second = ledger.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let s = second.session().expect("second");
        tx.send(()).expect("send");
        drop(s);
    });
    assert!(
        rx.recv_timeout(Duration::from_millis(300)).is_err(),
        "the second session must wait while the first holds the lock"
    );
    drop(first);
    rx.recv_timeout(Duration::from_secs(10))
        .expect("the second session proceeds once the first drops");
    handle.join().expect("join");
}
