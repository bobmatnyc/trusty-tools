//! Tests that the bounded-timeout wrappers on the memory hot path actually
//! fire (issue #906).
//!
//! Why: issue #906 required that every memory operation return within a bounded
//! time or an explicit error. Without a test that watches the timeout fire
//! we cannot be confident the wrappers are on the right await points.
//! What: Two flavours of test:
//!   1. `timeout_fires_on_embedder_init_with_tiny_limit` — sets
//!      `TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS=0` (instant expiry) and runs
//!      `shared_embedder()`'s init — `init_in` bounded by
//!      `embedder_init_timeout()` around a real `FastEmbedder::new()` — on a
//!      test-owned empty cell. The init *would* cold-init a real ONNX
//!      session (potentially blocking for minutes on CoreML). Instead it
//!      must return an explicit timeout error within milliseconds.
//!   2. `remember_succeeds_with_mock_embedder` — seeds the shared cell with
//!      `MockEmbedder` (no ONNX download) and performs a full `remember`
//!      round-trip, asserting success with normal timeouts.
//!
//! Test (1) never touches the process-wide `SHARED_EMBEDDER`, so the mock
//! seeding done by other tests in the same binary cannot pre-fill its cell
//! (#12358). It stays `#[ignore]` because the abandoned init starts a real
//! `FastEmbedder` load:
//!
//!   cargo test -p trusty-memory \
//!     retrieval::timeout_tests::tests::timeout_fires_on_embedder_init_with_tiny_limit \
//!     -- --include-ignored
//!
//! The `remember_succeeds_with_mock_embedder` test runs in the normal suite
//! (not ignored) because it only requires the mock path.
//!
//! Test: This file IS the test — see module docs for run instructions.

#[cfg(test)]
mod tests {
    use crate::engine::embed::{Embedder, FastEmbedder};
    use crate::engine::palace::{Palace, PalaceId};
    use crate::engine::retrieval::PalaceHandle;
    use crate::engine::retrieval::embedder::init_in;
    use crate::engine::timeouts;
    use anyhow::Context;
    use std::sync::Arc;
    use tempfile::tempdir;
    use tokio::sync::OnceCell;

    /// Why: Verify that `shared_embedder()`'s init returns an explicit error
    /// (not a hang) when the init ceiling is set to 0 seconds. This is the
    /// primary regression guard for issue #906 on the embedder-init path.
    /// What: Sets `TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS=0`, then runs the same
    /// init `shared_embedder()` runs — `init_in`, `embedder_init_timeout()`,
    /// `FastEmbedder::new()` — on a local empty cell, and asserts an `Err`
    /// containing the timeout message.
    /// Test: itself. Marked `#[ignore]` because the abandoned init starts a
    /// real `FastEmbedder` load — run with `--include-ignored`.
    #[tokio::test]
    #[ignore = "starts a real FastEmbedder load; run with --include-ignored"]
    async fn timeout_fires_on_embedder_init_with_tiny_limit() {
        // #5937: the default-value readers in `timeouts.rs` hold this lock.
        // #9271: the lib target's one env lock, now trusty-memory's.
        let _env = crate::env_test_lock::env_test_lock().lock().await;
        // #12358: a test-owned cell, not `SHARED_EMBEDDER` — earlier tests in
        // the same binary seed the process-wide cell with the mock, which
        // turned `shared_embedder()` into a cache hit that never timed out.
        let cell: OnceCell<Arc<dyn Embedder + Send + Sync>> = OnceCell::const_new();
        // Force a 0-second timeout so the init times out before it can succeed.
        // SAFETY: serialised by `env_test_lock`, held above for the whole test.
        unsafe {
            std::env::set_var("TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS", "0");
        }
        let result = init_in(&cell, timeouts::embedder_init_timeout(), || async {
            let e = FastEmbedder::new()
                .await
                .context("init shared FastEmbedder")?;
            Ok::<Arc<dyn Embedder + Send + Sync>, anyhow::Error>(Arc::new(e))
        })
        .await;
        unsafe {
            std::env::remove_var("TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS");
        }
        // `expect_err` requires T: Debug which Arc<dyn Embedder> doesn't
        // satisfy, so we match instead.
        let err = match result {
            Err(e) => e,
            Ok(_) => panic!("the embedder init must return Err when it times out, got Ok"),
        };
        assert!(
            matches!(err, crate::engine::EngineError::Embed(_)),
            "{err:?}"
        );
        let msg = format!("{err:#}");
        assert!(
            msg.contains("timed out") || msg.contains("FastEmbedder"),
            "error message must mention timeout: {msg}"
        );
    }

    /// Why: Confirm the full remember path succeeds with normal timeouts and
    /// a mock embedder (no ONNX download). This is the green-path regression
    /// guard: adding timeout wrappers must not break ordinary operation.
    /// What: Seeds `SHARED_EMBEDDER` with `MockEmbedder`, creates a
    /// temporary palace, calls `handle.remember(...)`, and asserts success.
    /// Test: itself.
    #[tokio::test]
    async fn remember_succeeds_with_mock_embedder() {
        // Seed the shared cell with the mock so no ONNX download is attempted.
        crate::engine::retrieval::seed_shared_embedder_with_mock();

        let dir = tempdir().unwrap();
        let palace = Palace {
            id: PalaceId::new("timeout-green"),
            name: "Timeout green".into(),
            description: None,
            created_at: chrono::Utc::now(),
            data_dir: dir.path().join("timeout-green"),
        };
        std::fs::create_dir_all(&palace.data_dir).unwrap();
        let handle = PalaceHandle::open(&palace).unwrap();

        let result = handle
            .remember(
                "bounded timeout green path".into(),
                crate::engine::palace::RoomType::General,
                vec![],
                0.5,
            )
            .await;

        assert!(
            result.is_ok(),
            "remember must succeed with mock embedder: {result:?}"
        );
    }

    /// Why: Verify that the write-lock timeout returns an explicit error when
    /// the lock is held indefinitely (simulated by holding it across an async
    /// sleep that exceeds the configured timeout).
    /// What: Acquires the per-palace `write_mutex` in a background task,
    /// then sets `TRUSTY_WRITE_LOCK_TIMEOUT_SECS=0` and attempts `remember`,
    /// which must time out on lock acquisition with the typed
    /// `WriteTimeout::LockWait` (#8749).
    /// Test: itself.
    #[tokio::test]
    async fn write_lock_timeout_returns_error_when_held() {
        // #5937: the default-value readers in `timeouts.rs` hold this lock.
        // #9271: the lib target's one env lock, now trusty-memory's.
        let _env = crate::env_test_lock::env_test_lock().lock().await;
        crate::engine::retrieval::seed_shared_embedder_with_mock();

        let dir = tempdir().unwrap();
        let palace = Palace {
            id: PalaceId::new("lock-timeout"),
            name: "Lock timeout".into(),
            description: None,
            created_at: chrono::Utc::now(),
            data_dir: dir.path().join("lock-timeout"),
        };
        std::fs::create_dir_all(&palace.data_dir).unwrap();
        let handle = PalaceHandle::open(&palace).unwrap();

        // Hold the write lock in a background task indefinitely until we
        // signal it to release.
        let mutex = handle.write_mutex_for_test();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let holder = tokio::spawn(async move {
            let _guard = mutex.lock().await;
            // Hold the lock until released by the test.
            let _ = release_rx.await;
        });
        // Give the holder a moment to acquire.
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;

        // Set a 0-second write-lock timeout so the next `remember` times out
        // immediately on lock acquisition.
        unsafe { std::env::set_var("TRUSTY_WRITE_LOCK_TIMEOUT_SECS", "0") };
        let result = handle
            .remember(
                "should time out on lock".into(),
                crate::engine::palace::RoomType::General,
                vec![],
                0.5,
            )
            .await;
        unsafe { std::env::remove_var("TRUSTY_WRITE_LOCK_TIMEOUT_SECS") };

        // Release the holder so it doesn't leak.
        let _ = release_tx.send(());
        let _ = holder.await;

        assert!(
            result.is_err(),
            "remember must return Err when write-lock times out, got Ok"
        );
        let err = result.expect_err("checked above");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("timed out") || msg.contains("write-lock"),
            "error must mention lock timeout: {msg}"
        );
        // #8749: a waiter that gives up gets a typed timeout naming the palace.
        // #9278 T3c-1: it stays in `EngineError::Other`, found through `internal()`.
        assert!(
            matches!(
                err.internal()
                    .and_then(|e| e.downcast_ref::<crate::engine::timeouts::WriteTimeout>()),
                Some(crate::engine::timeouts::WriteTimeout::LockWait { palace, .. })
                    if palace == "lock-timeout"
            ),
            "#8749: the lock-wait timeout must be typed: {msg}"
        );
    }
}
