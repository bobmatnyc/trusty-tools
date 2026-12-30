//! What the webhook drain does with a map-reduce review that has an unread
//! reply (#14133).
//!
//! Why: an unread reply sets `error`, and the drain retried every `error`. A
//! dry run was paid for again on each attempt, and a review that had been
//! posted ended in quarantine.
//! What: `review_target_with` runs the real map-reduce review of a local diff
//! with a fake reviewer, then the real finalisation against a loopback stub of
//! the GitHub API. No network.
//! Test: this module.

use super::*;
use crate::pipeline::post::{PostContext, finalize_review_at};
use crate::pipeline::pr_index::tests::{Registry, startup_config, two_repo_registry};
use crate::webhook_drain::{ReviewTarget, review_target_with};

/// A reviewer that cuts off the reply for file 1 and approves the rest.
fn one_cut_reply() -> Arc<CutReviewer> {
    CutReviewer::new(vec![(1, CUT.to_string(), "length")])
}

/// The base URL of a loopback server that accepts one review POST.
async fn github_that_accepts_a_review() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let api = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut raw = Vec::new();
        let mut buf = vec![0u8; 8192];
        loop {
            let n = sock.read(&mut buf).await.expect("read");
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw);
            let done = text.find("\r\n\r\n").is_some_and(|end| {
                let length = text.lines().find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                });
                length.is_none_or(|len| raw.len() - (end + 4) >= len)
            });
            if n == 0 || done {
                break;
            }
        }
        let body = r#"{"id":1,"html_url":"http://127.0.0.1/review/1"}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(reply.as_bytes()).await.expect("write");
        sock.shutdown().await.expect("shutdown");
    });
    api
}

/// The base URL of a loopback port nothing listens on.
fn github_that_refuses_connections() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    format!("http://{}", listener.local_addr().expect("addr"))
}

/// Drain one delivery through `reviewer`, posting to `api` unless `dry_run`.
/// Returns the drain's decision (`Err` keeps the delivery for a retry) and the
/// finalised review.
async fn drain(
    reviewer: &Arc<CutReviewer>,
    dry_run: bool,
    api: &str,
) -> (anyhow::Result<()>, crate::models::ReviewResult) {
    let logs = tempfile::tempdir().expect("tempdir");
    let mut base = startup_config(None);
    base.dry_run = dry_run;
    base.github_token = "fixture-token".to_string();
    base.log_dir = logs.path().to_path_buf();
    let deps = ReviewDeps {
        search: Arc::new(Registry::new(Some(two_repo_registry()))),
        ..deps(reviewer.clone())
    };
    let target = ReviewTarget {
        owner: "bobmatnyc".to_string(),
        repo: "trusty-tools".to_string(),
        pr: 42,
        head_sha: "deadbeef".to_string(),
        requested_reviewer: None,
    };
    let seen = Mutex::new(None);
    let decision = review_target_with(&base, deps, &target, |config, input, _deps| {
        let seen = &seen;
        async move {
            let reviewed = run(reviewer).await;
            let ctx = PostContext {
                owner: "bobmatnyc",
                repo: "trusty-tools",
                pr: 42,
                head_sha: "deadbeef",
                run_mode: RunMode::Cli, // the config's token, not App credentials
                dedup: None,
            };
            let result = finalize_review_at(
                api,
                reviewed,
                &config,
                input.trigger,
                input.allow_posting,
                false,
                false,
                ctx,
            )
            .await;
            *seen.lock().expect("lock") = Some(result.clone());
            result
        }
    })
    .await;
    let result = seen.into_inner().expect("lock").expect("the review ran");
    (decision, result)
}

/// #14133: a posted review is done, though `error` names its unread file.
#[tokio::test]
async fn drain_accepts_a_posted_review_with_an_unread_reply() {
    let api = github_that_accepts_a_review().await;
    let (decision, result) = drain(&one_cut_reply(), false, &api).await;
    assert!(result.posted, "{:?}", result.error);
    assert!(decision.is_ok(), "already posted: {decision:?}");
    let error = result.error.as_deref().unwrap_or_default();
    assert!(error.contains("src/mr1.rs"), "{error}");
    assert!(crate::run_output::run_is_failure(&result));
}

/// #14133: a dry run was never going to be posted, so one pass over the model
/// is enough.
#[tokio::test]
async fn drain_accepts_a_dry_run_with_an_unread_reply_after_one_pass() {
    let reviewer = one_cut_reply();
    let (decision, result) = drain(&reviewer, true, &github_that_refuses_connections()).await;
    assert!(!result.posted && result.dry_run);
    assert!(decision.is_ok(), "a retry pays again: {decision:?}");
    assert_eq!(reviewer.calls(), CHUNK_FILES + 1, "every file, once");
    assert_eq!(reviewer.synthesis_calls(), 1);
}

/// #14133: a failed post is retried, and its reason is not hidden by the
/// coverage error set before it.
#[tokio::test]
async fn drain_retries_a_failed_post_behind_an_unread_reply() {
    let api = github_that_refuses_connections();
    let (decision, result) = drain(&one_cut_reply(), false, &api).await;
    assert!(!result.posted);
    let reason = decision.expect_err("nothing was posted").to_string();
    for part in ["src/mr1.rs", "post failed"] {
        assert!(reason.contains(part), "{part}: {reason}");
    }
}

/// #14133: with no reply readable there is no review to keep, dry run or not.
#[tokio::test]
async fn drain_retries_an_unknown_review() {
    let reviewer = every_file(|_| CUT.to_string(), "length");
    let (decision, result) = drain(&reviewer, true, &github_that_refuses_connections()).await;
    assert_eq!(result.verdict, Verdict::Unknown);
    assert!(decision.is_err());
}
