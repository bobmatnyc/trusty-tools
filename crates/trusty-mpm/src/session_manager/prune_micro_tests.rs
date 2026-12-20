//! The ephemeral auto-reap tears down a finished `tcode-micro` session (#13775).
//!
//! Why: every micro request starts a new session, and a finished run leaves
//! its tmux session at an idle shell, marked `Stopped`. Only the ephemeral
//! reap tears such a session down unattended, so a micro record must be in
//! its scope even when the caller sent `ephemeral: false`.
//! What: creates a session per runtime through the real `create_with_id`
//! with `ephemeral: false`, marks it `Stopped` and older than the reap age,
//! and runs the real `reap_aged_ephemeral` over a fake tmux driver.
//! Test: this file IS the test module.

use chrono::Utc;

use super::super::record::{ManagedSessionId, ManagedSessionState};
use super::super::tests::{FAKE_SESSION_ID, make_manager_with_pane};
use super::MAX_EPHEMERAL_AGE_HOURS;
use crate::runtime::RuntimeKind;

/// A `Stopped` micro session older than the reap age is decommissioned and
/// its tmux session killed; a plain `tcode` one is left alone.
/// Test: itself.
#[tokio::test]
async fn a_finished_micro_session_is_torn_down_by_the_ephemeral_reap() {
    for (runtime, torn_down) in [(RuntimeKind::TcodeMicro, true), (RuntimeKind::Tcode, false)] {
        let dir = crate::test_support::hermetic_temp_dir();
        let (mgr, fake) = make_manager_with_pane(&dir).await;
        let id = ManagedSessionId::new();
        mgr.create_with_id(
            id,
            "a finished micro run".into(),
            None,
            None,
            None,
            None,
            None,
            runtime,
            false,
            false,
        )
        .await
        .expect("create");
        // The run ended: the runtime reaper marked it `Stopped`; the pane stays.
        let mut record = mgr.get(&id).await.expect("record");
        record.state = ManagedSessionState::Stopped;
        record.created_at = Utc::now() - chrono::Duration::hours(MAX_EPHEMERAL_AGE_HOURS + 1);
        mgr.store
            .write()
            .await
            .upsert(record)
            .await
            .expect("age the record");

        let reaped = mgr
            .reap_aged_ephemeral(chrono::Duration::hours(MAX_EPHEMERAL_AGE_HOURS))
            .await
            .expect("reap");

        assert_eq!(reaped, usize::from(torn_down), "{runtime:?}");
        let after = mgr.get(&id).await.expect("record").state;
        let want = if torn_down {
            ManagedSessionState::Decommissioned
        } else {
            ManagedSessionState::Stopped
        };
        assert_eq!(after, want, "{runtime:?}");
        let killed = fake.kill_calls.lock().expect("kill calls").clone();
        let was_killed = killed.iter().any(|k| k == FAKE_SESSION_ID);
        assert_eq!(was_killed, torn_down, "{runtime:?}: {killed:?}");
    }
}
