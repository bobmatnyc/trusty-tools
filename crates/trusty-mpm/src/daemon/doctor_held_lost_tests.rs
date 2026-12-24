//! #13883: the `held_lost_sessions` doctor row and the command it names.

use std::path::PathBuf;
use std::sync::Arc;

use super::{NAME, check_held_lost, held_lost_row};
use crate::core::doctor::CheckStatus;
use crate::session_manager::tmux_route::HeldLost;
use crate::session_manager::{
    FakeNoopTmuxDriver, ManagedSessionId, ManagedSessionState, SessionKind, SessionManager,
    StopCause,
};

/// An `Active` record with no tmux server identity, created now, on a
/// manager whose tmux lists no session: the reaper holds it.
async fn held_record() -> (tempfile::TempDir, SessionManager, ManagedSessionId) {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mgr = SessionManager::new(tmp.path(), Arc::new(FakeNoopTmuxDriver))
        .await
        .expect("session manager");
    let workspace = PathBuf::from("/tmp/test-held-lost-13883");
    let record = mgr
        .create(
            "held".into(),
            Some(workspace.clone()),
            None,
            None,
            None,
            None,
        )
        .await
        .expect("create");
    mgr.set_workspace(&record.id, workspace, ManagedSessionState::Active)
        .await
        .expect("set Active");
    let mut record = mgr.get(&record.id).await.expect("record");
    record.tmux_server = None;
    record.created_at = chrono::Utc::now();
    let id = record.id;
    mgr.store
        .write()
        .await
        .upsert(record)
        .await
        .expect("seed identity");
    (tmp, mgr, id)
}

/// The warning and the doctor line name the record, the reason and the
/// command: `tm session stop <id>` for an ordinary record, `tm fleet init`
/// for the Architect's, whose record refuses every verb.
#[tokio::test]
async fn a_held_record_names_itself_and_its_clearing_command_13883() {
    let (_tmp, mgr, id) = held_record().await;
    let mut record = mgr.get(&id).await.expect("record");
    let reason = "the record has no tmux server identity";

    let held = HeldLost::of(&record, reason);
    assert_eq!(held.clear, format!("tm session stop {id}"));
    let line = held.describe();
    for part in [id.to_string(), record.tmux_name.clone(), reason.to_owned()] {
        assert!(line.contains(&part), "{line} lacks {part}");
    }
    assert!(line.contains(&format!("`tm session stop {id}`")), "{line}");

    record.kind = SessionKind::Architect;
    let architect = HeldLost::of(&record, reason);
    assert_eq!(architect.clear, "tm fleet init");
    assert!(
        architect
            .describe()
            .ends_with("clear it with `tm fleet init` (relaunches the Architect session)"),
        "{}",
        architect.describe()
    );
    assert!(!line.contains("relaunches"), "{line}");
}

/// The row is `Ok` with none held, `Warn` naming each held record with its
/// command, and `Warn` (never `Ok`) when tmux could not be observed.
#[test]
fn the_doctor_row_names_each_held_record_and_its_command_13883() {
    let ok = held_lost_row(Ok(Vec::new()));
    assert_eq!((ok.name.as_str(), ok.status), (NAME, CheckStatus::Ok));

    let held = HeldLost {
        id: "abc".into(),
        tmux_name: "tm-abc".into(),
        reason: "the record has no tmux server identity",
        clear: "tm session stop abc".into(),
        clear_note: "",
    };
    let row = held_lost_row(Ok(vec![held.clone()]));
    assert_eq!(row.status, CheckStatus::Warn);
    assert!(row.message.contains(&held.describe()), "{}", row.message);
    assert!(
        row.message.contains("`tm session stop abc`"),
        "{}",
        row.message
    );

    let unknown = held_lost_row(Err("no tmux".into()));
    assert_eq!(unknown.status, CheckStatus::Warn);
    assert!(unknown.message.contains("no tmux"), "{}", unknown.message);
}

/// The command the row names clears the record: the row lists the held
/// record with `tm session stop <id>`; the stop that command sends
/// (`runtime_stop_core`'s `stop_reporting`, Deliberate) moves it to
/// `Stopped`, and the row then reads `Ok`.
#[tokio::test]
async fn tm_session_stop_clears_a_held_record_and_the_doctor_row_13883() {
    let (_tmp, mgr, id) = held_record().await;

    let before = check_held_lost(&mgr).await;
    assert_eq!(before.status, CheckStatus::Warn, "{}", before.message);
    assert!(
        before.message.contains(&format!("`tm session stop {id}`")),
        "{}",
        before.message
    );

    let report = mgr
        .stop_reporting(&id, StopCause::Deliberate)
        .await
        .expect("the named command clears the held record");
    assert_eq!(report.record.state, ManagedSessionState::Stopped);
    assert_eq!(
        mgr.get(&id).await.expect("record").state,
        ManagedSessionState::Stopped
    );

    let after = check_held_lost(&mgr).await;
    assert_eq!(after.status, CheckStatus::Ok, "{}", after.message);
}
