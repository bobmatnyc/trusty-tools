//! Counts the failed model calls of a run that may have been charged (#13793).
//!
//! Why: such a call reports no usage, so totals that leave it out read as known
//! and can be too low. Some are retried below the agent loop, where only the
//! transport sees the error, so the count belongs to the running task.
//! What: [`counting`] runs a future with a counter, [`note_failed_call`] raises
//! it and [`uncertain_calls`] reads it. Without a counter both do nothing.
//! Test: `task::micro_tests::context::failed_calls::*`.

use std::cell::Cell;

use trusty_common::inference::BedrockError;

use super::InferenceError;

tokio::task_local! {
    static UNCERTAIN: Cell<u32>;
}

/// Whether the provider may have charged for a call that failed with `error`.
///
/// Why: providers do not settle this for a rejected call. Read on 2026-12-19:
/// Bedrock's pages do not say; OpenRouter says both "not billed"
/// (<https://openrouter.ai/docs/guides/features/zero-completion-insurance>) and
/// that the prompt may be charged (<https://openrouter.ai/docs/api-reference/errors>).
/// What: `false` only for an error raised before anything is sent. A connection
/// error counts, because its type does not say whether the request left.
/// Test: `task::micro_tests::context::failed_calls::a_failure_without_success_leaves_the_totals_unknown`,
/// `task::micro_tests::context::failed_calls::an_error_before_sending_keeps_known_totals`.
fn may_have_been_charged(error: &InferenceError) -> bool {
    !matches!(
        error,
        InferenceError::MissingCredential { .. }
            | InferenceError::MissingConfig(_)
            | InferenceError::NoAdapterRegistered { .. }
            | InferenceError::Unsupported(_)
            | InferenceError::UnsupportedCapability { .. }
            | InferenceError::Bedrock(BedrockError::MissingCredential(_))
    )
}

/// Run `run` and say how many of its failed calls may have been charged; 0 when
/// `on` is `false`.
pub(crate) async fn counting<T>(on: bool, run: impl Future<Output = T>) -> (T, u32) {
    if !on {
        return (run.await, 0);
    }
    let counted = async move {
        let output = run.await;
        (output, uncertain_calls())
    };
    UNCERTAIN.scope(Cell::new(0), counted).await
}

/// Count one failed call, where its error is first seen, if it may have been
/// charged.
pub(crate) fn note_failed_call(error: &InferenceError) {
    if may_have_been_charged(error) {
        // An error here means that nobody counts, as in every other mode.
        let _ = UNCERTAIN.try_with(|calls| calls.set(calls.get().saturating_add(1)));
    }
}

/// The failed calls counted so far in the current task.
pub(crate) fn uncertain_calls() -> u32 {
    UNCERTAIN.try_with(Cell::get).unwrap_or(0)
}
