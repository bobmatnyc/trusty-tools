//! Map-reduce regressions for #14133: files past the call limit or the
//! character limit are not reviewed, and the review says so.
//!
//! Why: such files counted only as skipped, like a deleted file, so the review
//! was not marked partial and could end as a clean APPROVE.
//! What: drives `run_review` past the DEFAULT limits (40 calls, 1,000,000
//! characters) with a fake reviewer that approves everything. No network.
//! `#[serial]` keeps the tests that set `TRUSTY_REVIEW_MAP_*` out of the way.
//! Test: this module.

use super::*;
use serial_test::serial;

/// The default `max_calls`.
const CALL_LIMIT: usize = 40;

/// `count` one-line added files, `src/lim00.rs` onwards.
fn small_files(count: usize) -> String {
    (0..count)
        .map(|n| {
            format!(
                "diff --git a/src/lim{n:02}.rs b/src/lim{n:02}.rs\nnew file mode 100644\n\
                 --- /dev/null\n+++ b/src/lim{n:02}.rs\n@@ -0,0 +1,1 @@\n\
                 +pub fn lim_{n}() -> usize {{ {n} }}\n"
            )
        })
        .collect()
}

/// A deleted file, a pure rename and a binary file, as git prints them.
const NOTHING_TO_REVIEW: &str = "\
diff --git a/src/gone.rs b/src/gone.rs
deleted file mode 100644
--- a/src/gone.rs
+++ /dev/null
@@ -1,1 +0,0 @@
-pub fn gone() {}
diff --git a/src/before.rs b/src/moved.rs
similarity index 100%
rename from src/before.rs
rename to src/moved.rs
diff --git a/assets/logo.png b/assets/logo.png
index 1111111..2222222 100644
Binary files a/assets/logo.png and b/assets/logo.png differ
";

/// The paths [`NOTHING_TO_REVIEW`] carries.
const NOTHING_TO_REVIEW_PATHS: [&str; 3] = ["src/gone.rs", "src/moved.rs", "assets/logo.png"];

/// An added file of `hunks` hunks, each of at least `hunk_chars` characters.
fn large_file(path: &str, hunks: usize, hunk_chars: usize) -> String {
    let mut out = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n"
    );
    let mut start = 1;
    for h in 0..hunks {
        let mut body = String::new();
        let mut lines = 0;
        while body.len() < hunk_chars {
            lines += 1;
            body.push_str(&format!("+    let v_{h}_{lines} = compute_{h}({lines});\n"));
        }
        out.push_str(&format!("@@ -0,0 +{start},{lines} @@\n{body}"));
        start += lines;
    }
    out
}

/// Review `diff` with `llm`.
async fn run(diff: &str, llm: Arc<dyn LlmProvider>) -> crate::models::ReviewResult {
    let (source, _tmp) = local_source(diff);
    run_review(&ReviewConfig::load(None), input(source), deps(llm)).await
}

/// Whether the webhook drain, posting live, accepts a review that ended as
/// `result`; `false` keeps the delivery for a retry.
async fn drain_accepts(result: &crate::models::ReviewResult) -> bool {
    use crate::pipeline::pr_index::tests::{Registry, startup_config, two_repo_registry};
    let deps = ReviewDeps {
        search: Arc::new(Registry::new(Some(two_repo_registry()))),
        ..deps(Arc::new(RecordingReviewer::approving()))
    };
    let target = crate::webhook_drain::ReviewTarget {
        owner: "bobmatnyc".to_string(),
        repo: "trusty-tools".to_string(),
        pr: 42,
        head_sha: "deadbeef".to_string(),
        requested_reviewer: None,
    };
    let result = result.clone();
    let mut base = startup_config(None);
    base.dry_run = false;
    crate::webhook_drain::review_target_with(
        &base,
        deps,
        &target,
        move |_config, _input, _deps| async move { result },
    )
    .await
    .is_ok()
}

/// Assert a review whose only gap is code past a limit: partial, approved only
/// with reservations, and not a failed run. The body's notice names each of
/// `named` and none of `unnamed`; the JSON lists exactly `named`.
async fn assert_limit_only_partial(
    result: &crate::models::ReviewResult,
    named: &[&str],
    unnamed: &[&str],
) {
    assert_eq!(
        result.verdict,
        Verdict::ApproveWithReservations,
        "a review that skipped changed code must not approve: {:?}",
        result.error
    );
    assert_eq!(result.status, ReviewStatus::Degraded);
    assert_eq!(result.error, None, "a limit is not a pipeline error");
    assert!(!crate::run_output::run_is_failure(result), "`run` exits 0");
    assert!(drain_accepts(result).await, "a retry hits the same limit");
    let notice = result
        .review_body
        .lines()
        .find(|l| l.contains("Coverage notice"))
        .unwrap_or_default();
    for path in named {
        assert!(notice.contains(path), "{path} must be named: {notice}");
    }
    for path in unnamed {
        assert!(!notice.contains(path), "{path} is no gap: {notice}");
    }
    let json = serde_json::to_value(result).expect("serialises");
    assert_eq!(json["status"], "degraded");
    assert_eq!(json["over_limit_files"], serde_json::json!(named));
}

/// #14133: two files past the call limit are named, and the deleted, renamed
/// and binary files after them are not.
#[tokio::test]
#[serial]
async fn mapreduce_files_past_the_call_limit_make_the_review_partial() {
    let reviewer = Arc::new(RecordingReviewer::approving());
    let diff = small_files(CALL_LIMIT + 2) + NOTHING_TO_REVIEW;
    let result = run(&diff, reviewer.clone()).await;
    let mut unnamed = vec!["src/lim00.rs", "src/lim39.rs"];
    unnamed.extend(NOTHING_TO_REVIEW_PATHS);
    assert_limit_only_partial(&result, &["src/lim40.rs", "src/lim41.rs"], &unnamed).await;
    assert_eq!(
        reviewer.prompts().len(),
        CALL_LIMIT + 1,
        "the limit itself is unchanged: 40 files and one synthesis call"
    );
}

/// #14133: only the last part of `src/part.rs` is past the character limit, and
/// all of `src/whole.rs` is. Both are named; the small file that still fitted
/// is not.
#[tokio::test]
#[serial]
async fn mapreduce_code_past_the_character_limit_makes_the_review_partial() {
    let reviewer = Arc::new(RecordingReviewer::approving());
    // Nine 110,000-character parts fit in 1,000,000 characters; the tenth
    // does not, and neither does a 60,000-character file.
    let diff = large_file("src/part.rs", 10, 110_000)
        + &large_file("src/whole.rs", 1, 60_000)
        + &small_files(1);
    let result = run(&diff, reviewer.clone()).await;
    assert_limit_only_partial(&result, &["src/part.rs", "src/whole.rs"], &["src/lim00.rs"]).await;
    assert_eq!(
        reviewer.prompts().len(),
        11,
        "nine parts, the small file and one synthesis call"
    );
}

/// #14133: when no file was reviewed the verdict is UNKNOWN, and the error also
/// names the files that no call was made for.
#[tokio::test]
#[serial]
async fn mapreduce_no_file_reviewed_names_the_files_past_a_limit() {
    let failing = Arc::new(SelectivelyFailingReviewer::fail_on("pub fn lim_"));
    let result = run(&small_files(CALL_LIMIT + 1), failing).await;
    assert_eq!(result.verdict, Verdict::Unknown, "{:?}", result.error);
    let error = result.error.as_deref().unwrap_or_default();
    assert!(error.contains("src/lim40.rs"), "{error}");
    assert_eq!(result.status, ReviewStatus::Degraded);
    assert!(crate::run_output::run_is_failure(&result));
}

/// #14133: a failed file beside a file past the limit keeps the failed-file
/// treatment: `error` names both, and the run still counts as failed.
#[tokio::test]
#[serial]
async fn mapreduce_failed_file_beside_a_limit_is_still_a_failed_run() {
    let failing = Arc::new(SelectivelyFailingReviewer::fail_on("pub fn lim_7()"));
    let result = run(&small_files(CALL_LIMIT + 1), failing).await;
    assert_eq!(result.verdict, Verdict::ApproveWithReservations);
    assert_eq!(result.status, ReviewStatus::Degraded);
    let error = result.error.as_deref().unwrap_or_default();
    for path in ["src/lim07.rs", "src/lim40.rs"] {
        assert!(error.contains(path), "{path}: {error}");
    }
    assert!(crate::run_output::run_is_failure(&result));
    assert!(!drain_accepts(&result).await);
}

/// #14133: deleted, renamed and binary files hold no code to review, so they do
/// not make a review partial, even when every call is already spent.
#[tokio::test]
#[serial]
async fn mapreduce_deleted_and_binary_files_alone_are_not_a_gap() {
    let reviewer = Arc::new(RecordingReviewer::approving());
    let diff = small_files(CALL_LIMIT) + NOTHING_TO_REVIEW;
    let result = run(&diff, reviewer.clone()).await;
    assert_eq!(result.verdict, Verdict::Approve, "{:?}", result.error);
    assert_eq!(result.status, ReviewStatus::Completed);
    assert_eq!(result.error, None);
    assert!(!result.review_body.contains("Coverage notice"));
    let json = serde_json::to_value(&result).expect("serialises");
    assert!(json.get("over_limit_files").is_none(), "omitted when empty");
    assert_eq!(reviewer.prompts().len(), CALL_LIMIT + 1);
}

/// #14133: a capped list names what fits and counts the rest; an uncapped one
/// names every file.
#[test]
fn coverage_file_list_counts_what_it_leaves_out() {
    let files: std::collections::BTreeSet<String> =
        ["a.rs", "b.rs", "c.rs"].map(String::from).into();
    let list = |max| crate::pipeline::runner_mapreduce::file_list(&files, max);
    assert_eq!(list(usize::MAX), "`a.rs`, `b.rs`, `c.rs`");
    assert_eq!(list(14), "`a.rs`, `b.rs` and 1 more");
    assert_eq!(list(0), "`a.rs` and 2 more");
}
