//! Error arms of the #12349 requeue, against a killed `cat` child.
//!
//! Why: the requeue's success arm and its give-up arm run against a real
//! supervisor in `supervisor_recycle_tests.rs`. Its wait bound, a failing
//! replacement and an unmarked client need no supervisor, and the bound must
//! not cost the suite its production length.
//! What: a `cat` child killed before the call, so the call fails with a
//! transport error, wrapped as a [`TrackedClient`]; fake replacements answer
//! or fail on demand.
//! Test: this module.

use super::*;
use crate::embedder_client::StdioEmbedderClient;
use async_trait::async_trait;
use std::time::Instant;

/// A tracked client whose child is already dead: every call fails with a
/// transport error.
async fn dead_tracked() -> Arc<TrackedClient> {
    let mut child = tokio::process::Command::new("cat")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn cat");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let tracked = TrackedClient::new(StdioEmbedderClient::new(stdin, stdout));
    child.kill().await.expect("kill cat");
    tracked
}

/// A replacement that fails every call.
struct Failing;

#[async_trait]
impl EmbedderClient for Failing {
    async fn embed_batch(&self, _texts: Vec<String>) -> Result<Vec<Vec<f32>>, EmbedderError> {
        Err(EmbedderError::ModelError(
            "replacement out of memory".into(),
        ))
    }
}

/// #12349 error arm: a killed client whose replacement never arrives fails
/// at its wait bound, naming the requeue and the bound — it does not hang.
#[tokio::test]
async fn requeue_without_a_replacement_fails_at_its_bound() {
    let tracked = dead_tracked().await;
    tracked.mark_killed(Duration::from_millis(200));
    let started = Instant::now();
    let err = tokio::time::timeout(
        Duration::from_secs(10),
        tracked.embed_batch(vec!["a".into()]),
    )
    .await
    .expect("the requeue outlived its bound")
    .expect_err("a batch no sidecar answered reported success");
    assert!(started.elapsed() >= Duration::from_millis(200));
    let msg = err.to_string();
    assert!(msg.contains("requeue"), "{msg}");
    assert!(msg.contains("no replacement sidecar within"), "{msg}");
}

/// #12349 error arm: the replacement fails the re-sent batch. The error keeps
/// both the replacement's failure and the kill's cause.
#[tokio::test]
async fn requeue_the_replacement_fails_keeps_both_causes() {
    let tracked = dead_tracked().await;
    tracked.mark_killed(Duration::from_secs(10));
    tracked.hand_off(Arc::new(Failing));
    let err = tracked
        .embed_batch(vec!["a".into()])
        .await
        .expect_err("a batch the replacement failed reported success");
    let msg = err.to_string();
    assert!(msg.contains("requeue"), "{msg}");
    assert!(msg.contains("replacement out of memory"), "{msg}");
    assert!(msg.contains("kill cause"), "{msg}");
}

/// #12349 error arm: a crash the supervisor did not cause is not requeued;
/// the call fails at once with the transport error alone.
#[tokio::test]
async fn a_crash_the_supervisor_did_not_cause_is_not_requeued() {
    let tracked = dead_tracked().await;
    // A hand-off is present, so only the missing kill mark keeps it unused.
    tracked.hand_off(Arc::new(Failing));
    let err = tokio::time::timeout(
        Duration::from_secs(5),
        tracked.embed_batch(vec!["a".into()]),
    )
    .await
    .expect("an unmarked client waited for a hand-off")
    .expect_err("a dead sidecar answered");
    assert!(matches!(err, EmbedderError::Stdio(_)), "{err:?}");
    assert!(!err.to_string().contains("requeue"), "{err}");
}

/// #12349: an abandon after the hand-off does not replace it, and a second
/// abandon keeps the first reason.
#[tokio::test]
async fn abandon_only_settles_a_pending_hand_off() {
    let tracked = dead_tracked().await;
    tracked.abandon("first");
    tracked.abandon("second");
    assert!(matches!(&*tracked.handoff.borrow(), Handoff::Abandoned(r) if r == "first"));
    let tracked = dead_tracked().await;
    tracked.hand_off(Arc::new(Failing));
    tracked.abandon("late");
    assert!(matches!(&*tracked.handoff.borrow(), Handoff::To(_)));
}
