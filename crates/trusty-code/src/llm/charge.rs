//! Counts the failed model calls of a run that may have been charged (#13793).
//!
//! Why: such a call reports no usage, so totals that leave it out read as known
//! and can be too low. Some are retried below the agent loop, where only the
//! transport sees the error, so the count belongs to the running task.
//! (#14139) A call that the deadline drops mid-flight, the PM's or a delegated
//! coder's, is counted too, as cut off.
//! What: [`counting`] runs a future with the counters, [`note_failed_call`] and
//! [`note_cut_off_call`] raise them and [`uncertain_calls`] reads the failed
//! count. Without a counter all three do nothing.
//! Test: `task::micro_tests::context::failed_calls::*`,
//! `task::executor::tests::a_deadline_during_a_delegated_coders_call_leaves_the_totals_unknown`,
//! `task::executor::tests::a_failed_then_retried_call_in_normal_mode_leaves_the_totals_unknown`.

use std::cell::Cell;

use trusty_common::inference::BedrockError;

use super::InferenceError;

/// The model calls of one run that left its totals open (#13793, #14139).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct OpenCalls {
    /// Failed calls that may have been charged.
    pub(crate) failed: u32,
    /// Calls dropped before they ended: only the deadline drops one.
    pub(crate) cut_off: u32,
}

tokio::task_local! {
    static UNCERTAIN: Cell<OpenCalls>;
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

/// Run `run` and say which of its calls left the totals open.
///
/// #14139: in every mode; it was micro mode only.
pub(crate) async fn counting<T>(run: impl Future<Output = T>) -> (T, OpenCalls) {
    let counted = async move {
        let output = run.await;
        (output, UNCERTAIN.try_with(Cell::get).unwrap_or_default())
    };
    UNCERTAIN
        .scope(Cell::new(OpenCalls::default()), counted)
        .await
}

/// Apply `change` to the current task's counts; with no counter, nothing.
fn raise(change: impl FnOnce(&mut OpenCalls)) {
    // An error here means that nobody counts.
    let _ = UNCERTAIN.try_with(|calls| {
        let mut open = calls.get();
        change(&mut open);
        calls.set(open);
    });
}

/// Count one failed call, where its error is first seen, if it may have been
/// charged.
pub(crate) fn note_failed_call(error: &InferenceError) {
    if may_have_been_charged(error) {
        raise(|open| open.failed = open.failed.saturating_add(1));
    }
}

/// Count one call dropped before it ended (#14139).
pub(crate) fn note_cut_off_call() {
    raise(|open| open.cut_off = open.cut_off.saturating_add(1));
}

/// The failed calls counted so far in the current task.
pub(crate) fn uncertain_calls() -> u32 {
    UNCERTAIN.try_with(|calls| calls.get().failed).unwrap_or(0)
}
