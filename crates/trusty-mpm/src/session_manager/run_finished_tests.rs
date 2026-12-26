//! The finish fact of a one-shot run: its writer and its keep guard (#13833).
//!
//! Why: `tm __run-finished` writes `sessions.json` from the pane, beside a
//! daemon that holds its own copy of the store, so both the write and its
//! survival against a stale whole-record upsert need proof.
//! What: [`super::run_finished::record_run_finished`] on each exit status and
//! cause, and `keep_run_end` in `store.rs` against a stale copy, an observed
//! stop and a resume.
//! Test: this file IS the test module; run `cargo test -p trusty-mpm`.

use tempfile::TempDir;

use super::record::{ManagedSessionState, SessionRecord, StopCause};
use super::run_finished::{RunFinished, RunFinishedError, record_run_finished};
use super::store::{SessionStore, StoreError};

/// A minimal stored record: an Active `tcode` session with no stop cause.
const RECORD: &str = r#"{
    "id": "7a1c2b9e-8f3a-4b7d-9c1e-2a3b4c5d6e70", "task": "t", "tmux_name": "tm-run",
    "cwd": "/tmp", "state": "active", "created_at": "2026-12-19T00:00:00Z",
    "runtime": "tcode"
}"#;

/// A store under `dir` holding [`RECORD`] with `cause`, as the daemon wrote it.
async fn seeded(dir: &TempDir, cause: Option<StopCause>) -> SessionRecord {
    let mut record: SessionRecord = serde_json::from_str(RECORD).expect("record loads");
    record.stop_cause = cause;
    let mut store = SessionStore::load(dir.path()).await.expect("store");
    store.upsert(record.clone()).await.expect("seed");
    record
}

/// The record as a fresh reader of the file sees it.
async fn stored(dir: &TempDir, record: &SessionRecord) -> SessionRecord {
    let mut store = SessionStore::load(dir.path()).await.expect("store");
    store.get(&record.id).await.expect("record")
}

/// An interrupted run stays auto-resumable: any status but 0, 3, 5 and 6
/// writes nothing, and does not even open the store.
#[tokio::test]
async fn a_cut_off_exit_records_nothing() {
    let dir = TempDir::new().expect("tempdir");
    let record = seeded(&dir, None).await;
    let id = record.id.to_string();
    let before = std::fs::read(dir.path().join("sessions.json")).expect("store bytes");

    for status in [1, 2, 4, 7, 130, 137, -1] {
        let outcome = record_run_finished(dir.path(), &id, status).await;
        assert_eq!(outcome.expect("no error"), RunFinished::Failed(status));
    }
    let empty = TempDir::new().expect("tempdir");
    let outcome = record_run_finished(empty.path(), "not-an-id", 1).await;
    assert_eq!(outcome.expect("never opened"), RunFinished::Failed(1));

    let after = std::fs::read(dir.path().join("sessions.json")).expect("store bytes");
    assert_eq!(before, after, "the store must be byte for byte unchanged");
    assert_eq!(stored(&dir, &record).await.stop_cause, None);
}

/// Status 0 stamps `Completed` and leaves the state to the reaper; an
/// already-stamped `Unexpected` is replaced, because the reaper can win the race.
#[tokio::test]
async fn a_zero_exit_records_completed() {
    for cause in [None, Some(StopCause::Unexpected)] {
        let dir = TempDir::new().expect("tempdir");
        let record = seeded(&dir, cause).await;

        let outcome = record_run_finished(dir.path(), &record.id.to_string(), 0).await;

        assert_eq!(
            outcome.expect("recorded"),
            RunFinished::Recorded,
            "{cause:?}"
        );
        let after = stored(&dir, &record).await;
        assert_eq!(after.stop_cause, Some(StopCause::Completed), "{cause:?}");
        assert_eq!(after.state, ManagedSessionState::Active, "{cause:?}");
    }
}

/// #13833: 3, 5 and 6 are a run that ended by itself in error. The cause says
/// so, and is never `Completed`.
#[tokio::test]
async fn an_ended_with_error_exit_is_recorded_as_such() {
    for status in [3, 5, 6] {
        let dir = TempDir::new().expect("tempdir");
        let record = seeded(&dir, None).await;

        let outcome = record_run_finished(dir.path(), &record.id.to_string(), status).await;

        assert_eq!(outcome.expect("recorded"), RunFinished::Recorded);
        let after = stored(&dir, &record).await;
        assert_eq!(after.stop_cause, Some(StopCause::EndedInError), "{status}");
        assert_eq!(after.state, ManagedSessionState::Active, "{status}");
    }
}

/// #13833: a daemon copy read before the pane's write replaces a run that
/// ended in error neither with no cause nor with an observed stop.
#[tokio::test]
async fn a_stale_upsert_keeps_a_run_that_ended_in_error() {
    let dir = TempDir::new().expect("tempdir");
    let record = seeded(&dir, None).await;
    let mut daemon = SessionStore::load(dir.path()).await.expect("daemon store");
    let mut stale = daemon.get(&record.id).await.expect("stale read");
    record_run_finished(dir.path(), &record.id.to_string(), 5)
        .await
        .expect("recorded");

    daemon.upsert(stale.clone()).await.expect("stale upsert");
    let after = stored(&dir, &record).await;
    assert_eq!(after.stop_cause, Some(StopCause::EndedInError));

    stale.state = ManagedSessionState::Stopped;
    stale.stop_cause = Some(StopCause::Unexpected);
    daemon.upsert(stale).await.expect("observed stop");
    let after = stored(&dir, &record).await;
    assert_eq!(after.stop_cause, Some(StopCause::EndedInError));
    assert!(!after.is_auto_resumable());
}

/// A stop someone asked for, a parked resume and a terminal record keep what
/// they have; a bad id and a missing record are errors, never a silent success.
#[tokio::test]
async fn a_finish_never_overrides_a_deliberate_stop() {
    for cause in [Some(StopCause::Deliberate), Some(StopCause::ResumeFlapping)] {
        let dir = TempDir::new().expect("tempdir");
        let record = seeded(&dir, cause).await;
        let outcome = record_run_finished(dir.path(), &record.id.to_string(), 0).await;
        assert_eq!(outcome.expect("kept"), RunFinished::Kept, "{cause:?}");
        assert_eq!(stored(&dir, &record).await.stop_cause, cause);
    }

    let dir = TempDir::new().expect("tempdir");
    let mut record = seeded(&dir, None).await;
    record.state = ManagedSessionState::Decommissioned;
    let mut store = SessionStore::load(dir.path()).await.expect("store");
    store.upsert(record.clone()).await.expect("tombstone");
    let outcome = record_run_finished(dir.path(), &record.id.to_string(), 0).await;
    assert_eq!(outcome.expect("kept"), RunFinished::Kept);
    assert_eq!(stored(&dir, &record).await.stop_cause, None);

    let outcome = record_run_finished(dir.path(), "not-an-id", 0).await;
    assert!(
        matches!(outcome, Err(RunFinishedError::BadId(_))),
        "{outcome:?}"
    );
    let missing = super::record::ManagedSessionId::new().to_string();
    let outcome = record_run_finished(dir.path(), &missing, 0).await;
    assert!(
        matches!(
            outcome,
            Err(RunFinishedError::Store(StoreError::NotFound(_)))
        ),
        "{outcome:?}"
    );
}

/// A daemon copy read before the pane's write cannot erase `Completed`, while
/// a transition that changes the state (a resume) still clears it.
#[tokio::test]
async fn a_stale_upsert_keeps_a_completed_run() {
    let dir = TempDir::new().expect("tempdir");
    let record = seeded(&dir, None).await;
    let mut daemon = SessionStore::load(dir.path()).await.expect("daemon store");
    let mut stale = daemon.get(&record.id).await.expect("stale read");

    record_run_finished(dir.path(), &record.id.to_string(), 0)
        .await
        .expect("recorded");
    stale.task = "edited by a stale writer".into();
    daemon.upsert(stale.clone()).await.expect("stale upsert");
    let after = daemon.get(&record.id).await.expect("after");
    assert_eq!(
        after.stop_cause,
        Some(StopCause::Completed),
        "stale copy erased it"
    );
    assert_eq!(after.task, "edited by a stale writer");

    stale.stop_cause = Some(StopCause::Unexpected);
    daemon.upsert(stale).await.expect("stale unexpected");
    let after = daemon.get(&record.id).await.expect("after");
    assert_eq!(after.stop_cause, Some(StopCause::Completed));

    let mut stopped = after;
    stopped.state = ManagedSessionState::Stopped;
    daemon.upsert(stopped).await.expect("reaper stop");
    let mut resumed = daemon.get(&record.id).await.expect("read");
    resumed.state = ManagedSessionState::Active;
    resumed.stop_cause = None;
    daemon.upsert(resumed).await.expect("resume");
    assert_eq!(
        daemon.get(&record.id).await.expect("after").stop_cause,
        None
    );
}

/// An observed stop whose copy was read before the pane's write cannot replace
/// `Completed`, although it also moves the state. A deliberate stop still
/// does, and a run cut off after a resume is `Unexpected` again.
#[tokio::test]
async fn an_observed_stop_never_replaces_a_completed_run() {
    let dir = TempDir::new().expect("tempdir");
    let record = seeded(&dir, None).await;
    let mut daemon = SessionStore::load(dir.path()).await.expect("daemon store");
    let mut stopped = daemon.get(&record.id).await.expect("stale read");
    record_run_finished(dir.path(), &record.id.to_string(), 0)
        .await
        .expect("recorded");

    stopped.state = ManagedSessionState::Stopped;
    stopped.stop_cause = Some(StopCause::Unexpected);
    daemon.upsert(stopped.clone()).await.expect("observed stop");
    let after = stored(&dir, &record).await;
    assert_eq!(after.state, ManagedSessionState::Stopped);
    assert_eq!(after.stop_cause, Some(StopCause::Completed));
    assert!(!after.is_auto_resumable(), "a finished run stays down");

    let mut resumed = after.clone();
    resumed.state = ManagedSessionState::Active;
    resumed.stop_cause = None;
    daemon.upsert(resumed).await.expect("resume");
    daemon.upsert(stopped.clone()).await.expect("cut off");
    let cut_off = stored(&dir, &record).await;
    assert_eq!(cut_off.stop_cause, Some(StopCause::Unexpected));
    assert!(cut_off.is_auto_resumable(), "a cut-off run is resumed");

    daemon.upsert(after).await.expect("completed again");
    stopped.stop_cause = Some(StopCause::Deliberate);
    daemon.upsert(stopped).await.expect("deliberate stop");
    let asked = stored(&dir, &record).await;
    assert_eq!(asked.stop_cause, Some(StopCause::Deliberate));
}
