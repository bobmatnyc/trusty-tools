//! Turns a finished daemon run into the actionable [`TaskResult`] a caller
//! gets back from `session.status` (#4351).
//!
//! Why: `task::executor` knows the terminal `SessionStatus` and nothing else a
//! caller can act on. The refs it needs — did this run change anything, and
//! where did that land — are on disk, so somebody has to look. Keeping that
//! lookup here rather than inline keeps `executor.rs` under its SLOC cap and
//! makes the mapping testable against real temp repos without spawning an
//! agent loop.
//! What: [`build_task_result`] captures the working root a second time,
//! compares it against the before-snapshot the executor took, and folds the
//! outcome into a `TaskResult`. It reuses `run_task::diff` (the crate's ONE
//! working-tree snapshot implementation, which already stages into a throwaway
//! index rather than touching the user's) and
//! `trusty_common::catchup::git::capture_git_status` for the branch, rather
//! than spawning its own git.
//! Test: `tests::a_run_that_changed_a_file_reports_a_diff_ref_and_branch`,
//! `tests::a_run_that_changed_nothing_reports_none_refs`,
//! `tests::a_non_git_root_reports_no_diff_ref`,
//! `tests::pr_ref_is_never_invented`,
//! `tests::a_failed_run_reports_the_provider_error`,
//! `tests::a_reported_error_masks_key_ids_and_account_ids`.

use std::path::Path;

use crate::agent_loop::AgentLoopError;
use crate::run_task::diff::{Snapshot, capture_snapshot, diff_snapshots};
use crate::session::{SessionRegistry, SessionStatus, TaskResult, TaskResultStatus};

/// Record a diagnostic log line and transition the session to `Failed`.
///
/// Why: a PM-config load failure happens before any loop runs, so there is
/// no transcript/usage to persist — just the terminal state and a reason an
/// operator (or a future `session.get_transcript`) can see.
///
/// #4351: also records a refless `Failed` `TaskResult` carrying `message`, so
/// a caller reading `session.status` gets the same shaped answer here as it
/// does from a run that actually executed. No turn ran, so there is nothing on
/// disk to point at — every ref stays `None` rather than being guessed.
pub(super) async fn finish_with_failure(
    registry: &SessionRegistry,
    session_id: &str,
    message: &str,
) {
    let _ = registry.record_log(session_id, "error", message);
    registry.set_task_result(
        session_id,
        TaskResult::new(TaskResultStatus::Failed).with_summary(Some(message.to_string())),
    );
    registry
        .durable_end_run(session_id, SessionStatus::Failed)
        .await; // #12518
    let _ = registry.finish(session_id, SessionStatus::Failed);
    registry.finish_execution(session_id);
}

/// The terminal status of a run that ended with `result`, and the failure text
/// for its [`TaskResult`]; a failure or a pause is also written to the session's
/// log.
///
/// Test: `task::micro_tests::context::an_abnormal_stop_fails_the_run`.
pub(super) fn record_ending(
    registry: &SessionRegistry,
    session_id: &str,
    result: Result<(), AgentLoopError>,
) -> (SessionStatus, Option<String>) {
    // #2207/#3888: matched EXHAUSTIVELY over every `AgentLoopError` variant
    // (not a catch-all) so the compiler forces a decision the next time that
    // enum grows one — a catch-all is exactly how #3888 happened the first
    // time (`TurnCapExceeded` silently absorbed into `Failed`). `Llm` is a
    // genuine failure. `Timeout`/`TurnCapExceeded` are cooperative pauses,
    // not failures — `pm_transcript` was already persisted unconditionally
    // before this call, so the next `task.run` continues right where this one
    // left off;
    // `DeadlineExceeded`/`TurnCapExceeded` are distinct resumable statuses so
    // a consumer can tell "timed out" from "used its turn budget".
    // `StoppedBySignal` is NOT wired into this `pm_loop` today (no
    // `.with_stop_signal(...)` call in `task::executor`), so this arm is dead code for now
    // — but its mapping still matters for whoever wires it in later.
    // Deliberately grouped with `Llm` as `Failed` rather than assumed
    // resumable: `AgentLoop::with_stop_signal` has exactly one caller in the
    // crate today (`run_task::mod`, wired to
    // `RedelegationCapSignal::is_cap_reached()`), and that signal's own doc
    // (`run_task::redelegation`) is explicit that it fires for "a genuinely
    // broken run whose delegations keep failing" and "stopping really is
    // correct" at that point — a stop-and-stay-stopped condition, not a
    // cooperative pause like the turn cap. Whoever wires a DIFFERENT signal
    // into this loop must revisit this arm on its own merits rather than
    // inherit this default.
    // #12453: the failure text also goes into the TaskResult run-task reads.
    let mut run_error = None;
    let terminal_status = match result {
        Ok(()) => SessionStatus::Finished,
        Err(AgentLoopError::Cancelled { .. }) => SessionStatus::Cancelled,
        Err(e @ AgentLoopError::Timeout { .. }) => {
            let _ = registry.record_log(session_id, "error", &format!("run failed: {e}"));
            run_error = Some(e.to_string());
            SessionStatus::DeadlineExceeded
        }
        Err(e @ AgentLoopError::TurnCapExceeded { .. }) => {
            let _ =
                registry.record_log(session_id, "info", &format!("run paused (resumable): {e}"));
            SessionStatus::TurnCapExceeded
        }
        Err(e @ (AgentLoopError::Llm(_) | AgentLoopError::StoppedBySignal { .. })) => {
            let _ = registry.record_log(session_id, "error", &format!("run failed: {e}"));
            run_error = Some(e.to_string());
            SessionStatus::Failed
        }
    };
    (terminal_status, run_error)
}

/// Fold a finished run's terminal status and on-disk footprint into a
/// [`TaskResult`].
///
/// Why: see the module docs. Called once, immediately before
/// `SessionRegistry::finish`, so the result and the status land together.
/// What: `before` is the snapshot the executor took at run start. A run whose
/// after-snapshot differs reports `diff_ref` — the git tree object SHA naming
/// the post-run state, which is a real ref a caller can `git show`. A non-git
/// root has no such ref, so it reports `None` while still saying in `summary`
/// that something changed. `pr_ref` is always `None`: nothing in this daemon
/// opens a pull request, and inventing one would be worse than admitting it.
/// `error` (#12453) is the run's failure text; masked, it becomes the
/// result's `error` and is appended to `summary`.
/// Every probe is fail-open — a git error degrades a field to `None`, it never
/// fails the run, which has already completed by the time this is called.
/// Test: `tests::a_run_that_changed_a_file_reports_a_diff_ref_and_branch`,
/// `tests::a_run_that_changed_nothing_reports_none_refs`,
/// `tests::a_non_git_root_reports_no_diff_ref`,
/// `tests::pr_ref_is_never_invented`,
/// `tests::a_failed_run_reports_the_provider_error`.
pub(super) fn build_task_result(
    status: SessionStatus,
    before: &Snapshot,
    root: &Path,
    error: Option<&str>,
) -> TaskResult {
    let after = capture_snapshot(root);
    let changed = !diff_snapshots(before, &after).trim().is_empty();
    let diff_ref = if changed { tree_ref(&after) } else { None };
    let branch = trusty_common::catchup::git::capture_git_status(root).branch;
    let result_status = TaskResultStatus::from_session_status(status);
    // #12453: the caller sees why a run failed, with credentials masked.
    let error = error.map(redact_error);
    let mut summary = summarise(
        result_status,
        changed,
        diff_ref.as_deref(),
        branch.as_deref(),
    );
    if let Some(error) = &error {
        summary = format!("{summary}; error: {error}");
    }

    TaskResult::new(result_status)
        .with_diff_ref(diff_ref)
        .with_branch(branch)
        .with_pr_ref(None)
        .with_summary(Some(summary))
        .with_error(error)
}

/// A run's error text with credentials and AWS account ids masked.
///
/// Why (#12453): the text reaches a user and a JSON report, and an AWS SDK
/// error can quote an access key id (`Credential=AKIA…`) or an ARN account id.
/// What: masks ARN account ids, then every secret-shaped word.
/// Test: `tests::a_reported_error_masks_key_ids_and_account_ids`.
pub(crate) fn redact_error(error: &str) -> String {
    let masked = trusty_common::inference::bedrock::arn::mask_account_ids(error);
    trusty_common::catchup::secret_scrub::scrub_secret_like(&masked).into_owned()
}

/// The git tree object SHA of a snapshot, when it has one.
fn tree_ref(after: &Snapshot) -> Option<String> {
    match after {
        Snapshot::Git { tree, .. } if !tree.is_empty() => Some(tree.clone()),
        _ => None,
    }
}

/// One line a caller can show a user verbatim.
fn summarise(
    status: TaskResultStatus,
    changed: bool,
    diff_ref: Option<&str>,
    branch: Option<&str>,
) -> String {
    let change = match (changed, diff_ref) {
        (true, Some(r)) => format!("changes captured at {r}"),
        (true, None) => "changes captured".to_string(),
        (false, _) => "no changes".to_string(),
    };
    match branch {
        Some(b) => format!("{}: {change} on branch {b}", status.as_str()),
        None => format!("{}: {change}", status.as_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Initialise a real git repo with one commit so `capture_snapshot` takes
    /// the `Snapshot::Git` path and a branch name is resolvable.
    fn git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for args in [
            vec!["init", "--initial-branch=main"],
            vec!["config", "user.email", "t@example.invalid"],
            vec!["config", "user.name", "t"],
        ] {
            let ok = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(&args)
                .output()
                .expect("git runs")
                .status
                .success();
            assert!(ok, "git {args:?} failed");
        }
        std::fs::write(root.join("seed.txt"), "seed\n").expect("write seed");
        for args in [
            vec!["add", "-A"],
            vec!["commit", "-m", "seed", "--no-gpg-sign"],
        ] {
            let ok = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(&args)
                .output()
                .expect("git runs")
                .status
                .success();
            assert!(ok, "git {args:?} failed");
        }
        dir
    }

    /// #4351 acceptance: a run that touched a file reports a real ref, the
    /// branch it landed on, and a status derived from the session's own
    /// terminal state.
    #[test]
    fn a_run_that_changed_a_file_reports_a_diff_ref_and_branch() {
        let dir = git_repo();
        let root = dir.path();
        let before = capture_snapshot(root);

        std::fs::write(root.join("written-by-the-run.txt"), "hello\n").expect("write");

        let result = build_task_result(SessionStatus::Finished, &before, root, None);
        assert_eq!(result.status, TaskResultStatus::Success);
        let diff_ref = result.diff_ref.expect("a changed git tree yields a ref");
        assert_eq!(
            diff_ref.len(),
            40,
            "expected a git tree object SHA, got {diff_ref:?}"
        );
        assert_eq!(result.branch.as_deref(), Some("main"));
        let summary = result.summary.expect("summary");
        assert!(
            summary.contains(&diff_ref) && summary.contains("main"),
            "summary must name the ref and the branch: {summary}"
        );
    }

    /// #4351 acceptance: a run that changed nothing reports `None` refs and
    /// still reports its status.
    #[test]
    fn a_run_that_changed_nothing_reports_none_refs() {
        let dir = git_repo();
        let root = dir.path();
        let before = capture_snapshot(root);

        let result = build_task_result(SessionStatus::TurnCapExceeded, &before, root, None);
        assert_eq!(result.status, TaskResultStatus::Partial);
        assert_eq!(result.diff_ref, None);
        assert_eq!(result.pr_ref, None);
        assert_eq!(
            result.summary.as_deref(),
            Some("partial: no changes on branch main")
        );
    }

    /// A plain directory has no git ref to report, but the run's status and
    /// the fact that something changed still come through.
    #[test]
    fn a_non_git_root_reports_no_diff_ref() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let before = capture_snapshot(root);
        std::fs::write(root.join("a.txt"), "a\n").expect("write");

        let result = build_task_result(SessionStatus::Finished, &before, root, None);
        assert_eq!(result.status, TaskResultStatus::Success);
        assert_eq!(result.diff_ref, None);
        assert_eq!(result.branch, None);
        assert_eq!(result.summary.as_deref(), Some("success: changes captured"));
    }

    /// The provider message a live Bedrock trial got back (#12453).
    const CACHE_POINT_REJECTION: &str = "LLM call failed: Bedrock API error (status 400): \
        ConverseStream call failed (model=bedrock/us.amazon.ergo-1.0, region=us-east-1): \
        service error: ValidationException: This model doesn't support the cachePoint field. \
        Remove cachePoint and try again.";

    /// Why (#12453): a run that failed on a provider error reported only
    /// `failed: no changes`, so the caller could not see why it failed.
    /// What: a failed run handed the loop error carries it in `error` and in
    /// `summary`; a run with no error carries no `error`.
    /// Test: this test.
    #[test]
    fn a_failed_run_reports_the_provider_error() {
        let dir = git_repo();
        let root = dir.path();
        let before = capture_snapshot(root);

        let result = build_task_result(
            SessionStatus::Failed,
            &before,
            root,
            Some(CACHE_POINT_REJECTION),
        );
        assert_eq!(result.status, TaskResultStatus::Failed);
        let error = result
            .error
            .as_deref()
            .expect("a failed run names its error");
        assert!(
            error.contains("doesn't support the cachePoint field"),
            "error must carry the provider message: {error}"
        );
        let summary = result.summary.as_deref().expect("summary");
        assert!(
            summary.starts_with("failed: no changes") && summary.contains("cachePoint"),
            "summary must keep the outcome and add the provider message: {summary}"
        );

        let clean = build_task_result(SessionStatus::Finished, &before, root, None);
        assert_eq!(clean.error, None);
    }

    /// Why (#12453): the error text reaches a user and a log, so it must not
    /// carry an access key id or an AWS account id an SDK error can quote.
    /// What: an error quoting both comes back with neither.
    /// Test: this test.
    #[test]
    fn a_reported_error_masks_key_ids_and_account_ids() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let before = capture_snapshot(root);
        let raw = "SignatureDoesNotMatch: Credential=AKIAIOSFODNN7EXAMPLE/20261202/us-east-1/bedrock \
                   model=arn:aws:bedrock:us-east-1:123456789012:inference-profile/x";

        let result = build_task_result(SessionStatus::Failed, &before, root, Some(raw));
        let error = result.error.expect("a failed run names its error");
        assert!(
            error.contains("SignatureDoesNotMatch"),
            "the error kind survives: {error}"
        );
        for secret in ["AKIAIOSFODNN7EXAMPLE", "123456789012"] {
            assert!(!error.contains(secret), "{secret} leaked: {error}");
            assert!(
                !result
                    .summary
                    .as_deref()
                    .unwrap_or_default()
                    .contains(secret),
                "{secret} leaked into the summary"
            );
        }
    }

    /// The daemon never opens a pull request, so it never claims one.
    #[test]
    fn pr_ref_is_never_invented() {
        let dir = git_repo();
        let root = dir.path();
        let before = capture_snapshot(root);
        std::fs::write(root.join("b.txt"), "b\n").expect("write");

        for status in [
            SessionStatus::Finished,
            SessionStatus::Failed,
            SessionStatus::Cancelled,
            SessionStatus::DeadlineExceeded,
        ] {
            assert_eq!(build_task_result(status, &before, root, None).pr_ref, None);
        }
    }
}
