//! #13800: wait out the embedder init deadline without discarding a late
//! success.
//!
//! Why: the first python start bootstraps a 2-3 GB venv inside
//! `build_embedder`, which outlasts the 60 s init deadline. The old
//! `tokio::time::timeout(.., init_handle)` dropped the `JoinHandle` on the
//! deadline, so the init finished minutes later into a dropped result and the
//! daemon stayed in `embedder=error` until a restart.
//! What: [`await_embedder_init`] logs the deadline, keeps the handle, and
//! still returns the embedder when the init finishes. The embedder stays
//! `initializing` until then; only the init's own failure records an error.
//! Test: `embedder_init_wait_tests.rs`.

use std::fmt::Display;
use std::time::Duration;

use colored::Colorize;
use tokio::task::JoinHandle;

use crate::service::SearchAppState;

/// Await the embedder init task, past its deadline if need be.
///
/// Why: a slow first bootstrap is not a failure; only an `Err` or a panic
/// from the init itself is. So while the init runs, `/health` must read
/// `initializing` and `POST /indexes` must answer the retryable
/// "initializing" 503, not the final init-failure one.
/// What: on the deadline, logs a warning and keeps awaiting the same handle;
/// it records no error, so readiness stays `false` with no error set. Returns
/// `Some(value)` when the init succeeds, before or after the deadline; the
/// caller installs it. Returns `None` after recording the init's own error or
/// panic; it never reports ready for a failed init.
/// Test: `late_init_success_after_the_deadline_is_returned`,
/// `late_init_failure_after_the_deadline_stays_an_error`,
/// `health_reads_initializing_past_the_deadline`,
/// `create_index_answers_initializing_past_the_deadline`.
pub async fn await_embedder_init<T, E: Display>(
    state: SearchAppState,
    timeout: Duration,
    mut handle: JoinHandle<Result<T, E>>,
) -> Option<T> {
    let secs = timeout.as_secs();
    let joined = match tokio::time::timeout(timeout, &mut handle).await {
        Ok(joined) => joined,
        Err(_elapsed) => {
            // The blocking init thread cannot be cancelled (native ORT code,
            // or a venv download); keep its handle and take its result later.
            tracing::warn!(
                "embedder init timed out after {secs}s — still waiting for it \
                 to finish (a first python venv bootstrap can take minutes; \
                 TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS raises the limit, see \
                 GitHub #121)"
            );
            // #13800: no `install_embedder_error` here — a running init is
            // `initializing`, not a failure (AC2).
            eprintln!(
                "{} embedder init still running after {secs}s — see GitHub #121. \
                 Daemon is up in BM25-only mode until the init finishes.",
                "✗".red()
            );
            // #13800: keep waiting instead of dropping the handle, so a late
            // success still installs without a daemon restart.
            let late = handle.await;
            if matches!(late, Ok(Ok(_))) {
                tracing::info!("embedder init finished after the {secs}s deadline");
            }
            late
        }
    };
    match joined {
        Ok(Ok(value)) => Some(value),
        Ok(Err(e)) => {
            state
                .install_embedder_error(format!("embedder init failed: {e}"))
                .await;
            eprintln!(
                "{} embedder failed to initialize: {e}\n\
                 Daemon is up but running BM25-only. Check the model cache at \
                 ~/Library/Caches/trusty-search/models/ and network access.",
                "✗".red()
            );
            None
        }
        Err(join_err) => {
            state
                .install_embedder_error(format!("embedder init task panicked: {join_err}"))
                .await;
            None
        }
    }
}
