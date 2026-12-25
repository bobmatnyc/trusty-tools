//! A review that does not post leaves no in-progress dedup claim (#9348).
//!
//! Why: CLI `run` claimed `owner/repo/pr/head_sha` on every GitHub run,
//! `--dry-run` included. A dry run never completed or released that claim,
//! and neither did a failed live post, so a live review of the same head
//! failed with `InProgressElsewhere` until the 7200s stale TTL expired.
//! What: drives the real pipeline down the GitHub path through the fake
//! [`PrSource`](crate::pipeline::optional_context::PrSource) from
//! `runner_optional_context_off_tests.rs`, with a real tempdir `DedupStore`,
//! and checks the store afterwards with a second `claim`.
//! Test: `dry_run_leaves_no_in_progress_claim`,
//! `dry_run_never_claims_over_another_holder`,
//! `dry_run_abort_keeps_a_completed_record`, `failed_post_releases_its_claim`,
//! `connect_failure_releases_its_claim`,
//! `live_run_on_a_completed_head_is_still_skipped`,
//! `a_skipped_run_reports_unknown`.

use super::optional_context_off::{BODY, FakePrSource, HEAD_SHA, billing_diff, hermetic_config};
use super::*;
use crate::pipeline::optional_context::OptionalContextRequest;
use crate::pipeline::post::{PostContext, finalize_review, finalize_review_at};
use crate::store::{ClaimOutcome, DedupStore};

const OWNER: &str = "acme";
const REPO: &str = "billing";
const PR: u64 = 7;

/// A store on a fresh file; the directory guard keeps the file alive.
fn fresh_store() -> (Arc<DedupStore>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = DedupStore::open(&dir.path().join("dedup.redb")).expect("open");
    (Arc::new(store), dir)
}

/// The input CLI `run` builds for `acme/billing#7`: posting allowed, with
/// `trigger` deciding live or dry.
fn run_input(trigger: TriggerDecision) -> ReviewInput {
    ReviewInput {
        diff_source: DiffSource::Github {
            owner: OWNER.to_string(),
            repo: REPO.to_string(),
            pr: PR,
            token: "fixture-token".to_string(),
        },
        reviewer_model: "stub/reviewer".to_string(),
        write_log: false,
        print_result: false,
        trigger,
        run_mode: RunMode::Cli,
        allow_posting: true,
        caller_context: CallerContext::default(),
        surface: InvocationSurface::Interactive,
    }
}

/// Run one review of the fixture PR against `store`.
async fn review(
    config: &ReviewConfig,
    trigger: TriggerDecision,
    llm: FakeLlm,
    store: &Arc<DedupStore>,
) -> ReviewResult {
    let mut deps = ready_deps(Arc::new(llm), None);
    deps.dedup = Some(Arc::clone(store));
    let mut options = ReviewOptions::new(OptionalContextRequest::default());
    options.pr_source = Some(Arc::new(FakePrSource::new(BODY, &billing_diff())));
    run_review_with(config, run_input(trigger), deps, options)
        .await
        .result
}

/// What a later claim of the fixture head sees.
async fn next_claim(store: &Arc<DedupStore>) -> ClaimOutcome {
    store.claim(OWNER, REPO, PR, HEAD_SHA).await.expect("claim")
}

/// REGRESSION (#9348), arm (a): a dry run — forced by the trigger, or by the
/// config flag the webhook worker defers to — must leave no `InProgress`.
/// What: a dry run of the fixture head, then a second claim of that head.
/// Test: this test. Fails pre-fix: the second claim is `InProgressElsewhere`.
#[tokio::test]
async fn dry_run_leaves_no_in_progress_claim() {
    for (trigger, config_dry_run) in [
        (TriggerDecision::ForceDryRun, false),
        (TriggerDecision::None, true),
    ] {
        let (store, _dir) = fresh_store();
        let mut config = hermetic_config();
        config.dry_run = config_dry_run;

        let out = review(&config, trigger, FakeLlm::approves(), &store).await;
        assert!(out.dry_run && !out.posted, "{trigger:?}: a dry run");

        assert_eq!(
            next_claim(&store).await,
            ClaimOutcome::Claimed,
            "{trigger:?}: a dry run must not strand an InProgress claim"
        );
    }
}

/// REGRESSION (#9348), arm (d): a dry run never claims, so a live review
/// holding the head neither blocks it nor loses its claim to it.
/// What: another holder claims the head; a dry run reviews it; the holder's
/// claim is still in progress afterwards.
/// Test: this test. Fails pre-fix: the dry run hit the holder's claim and
/// reported "not reviewed" with `Verdict::Unknown`.
#[tokio::test]
async fn dry_run_never_claims_over_another_holder() {
    let (store, _dir) = fresh_store();
    assert_eq!(next_claim(&store).await, ClaimOutcome::Claimed);

    let out = review(
        &hermetic_config(),
        TriggerDecision::ForceDryRun,
        FakeLlm::approves(),
        &store,
    )
    .await;

    assert_eq!(
        out.verdict,
        Verdict::Approve,
        "the dry run must review, not stop at the dedup claim: {:?}",
        out.error
    );
    assert_eq!(
        next_claim(&store).await,
        ClaimOutcome::InProgressElsewhere,
        "the live holder's claim must survive the dry run"
    );
}

/// Guard (#9348): a dry run that aborts must not release a record it never
/// claimed — here the `Completed` record a live post wrote.
/// What: the head is completed; a dry run of it aborts on an LLM error; a
/// later claim is still `Skipped`.
/// Test: this test. Fails if `abort_dry` releases for a run that cannot post.
#[tokio::test]
async fn dry_run_abort_keeps_a_completed_record() {
    let (store, _dir) = fresh_store();
    assert_eq!(next_claim(&store).await, ClaimOutcome::Claimed);
    store
        .complete(OWNER, REPO, PR, HEAD_SHA)
        .await
        .expect("complete");

    let out = review(
        &hermetic_config(),
        TriggerDecision::ForceDryRun,
        FakeLlm::errors("provider down"),
        &store,
    )
    .await;
    assert!(out.dry_run && !out.posted);

    assert_eq!(
        next_claim(&store).await,
        ClaimOutcome::Skipped,
        "a completed review must still suppress a live re-run"
    );
}

/// REGRESSION (#9348), arm (b): a live post that fails before its POST is
/// sent releases the claim, so a retry can run.
/// What: the head is claimed as `claim_slot` would; `finalize_review` posts
/// live in serve mode with no App credentials, so token resolution fails
/// before any request; a retry's claim then succeeds. No network is used.
/// Test: this test. Fails pre-fix: the retry's claim is `InProgressElsewhere`.
#[tokio::test]
async fn failed_post_releases_its_claim() {
    let (store, dir) = fresh_store();
    assert_eq!(next_claim(&store).await, ClaimOutcome::Claimed);
    let mut config = hermetic_config();
    config.dry_run = false;
    config.log_dir = dir.path().to_path_buf();

    let mut result = ReviewResult::new(OWNER, REPO, PR, "t", "u");
    result.head_sha = HEAD_SHA.to_string();
    let out = finalize_review(
        result,
        &config,
        TriggerDecision::ForceLive,
        true,
        false,
        false,
        PostContext {
            owner: OWNER,
            repo: REPO,
            pr: PR,
            head_sha: HEAD_SHA,
            run_mode: RunMode::Serve,
            dedup: Some(&store),
        },
    )
    .await;

    assert!(!out.posted && out.dry_run, "the post failed");
    let error = out.error.expect("a failed post explains itself");
    assert!(error.starts_with("post failed"), "{error}");
    assert_eq!(
        next_claim(&store).await,
        ClaimOutcome::Claimed,
        "a post that never left must not block the retry"
    );
}

/// REGRESSION (#9348), arm (b): a live post whose connection is refused
/// reached no one, so it releases the claim — the offline or off-VPN case.
/// What: the head is claimed as `claim_slot` would; `finalize_review_at`
/// posts with a CLI token to a closed local port; a retry's claim succeeds.
/// No network is used.
/// Test: this test. Fails when a connect failure counts as sent: the retry's
/// claim is then `InProgressElsewhere`.
#[tokio::test]
async fn connect_failure_releases_its_claim() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let api = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener); // the port is now closed
    let (store, dir) = fresh_store();
    assert_eq!(next_claim(&store).await, ClaimOutcome::Claimed);
    let mut config = hermetic_config();
    config.dry_run = false;
    config.log_dir = dir.path().to_path_buf();
    config.github_token = "fixture-token".to_string();

    let mut result = ReviewResult::new(OWNER, REPO, PR, "t", "u");
    result.head_sha = HEAD_SHA.to_string();
    let out = finalize_review_at(
        &api,
        result,
        &config,
        TriggerDecision::ForceLive,
        true,
        false,
        false,
        PostContext {
            owner: OWNER,
            repo: REPO,
            pr: PR,
            head_sha: HEAD_SHA,
            run_mode: RunMode::Cli,
            dedup: Some(&store),
        },
    )
    .await;

    assert!(!out.posted && out.dry_run, "the post failed");
    let error = out.error.expect("a failed post explains itself");
    assert!(error.starts_with("post failed"), "{error}");
    assert_eq!(
        next_claim(&store).await,
        ClaimOutcome::Claimed,
        "a refused connection must not block the retry"
    );
}

/// Control (#9348), arm (c): a completed live post still suppresses a live
/// re-run of the same head, and a dry run in between does not undo it.
/// What: the head carries the `Completed` record the successful-post arm of
/// `finalize_review` writes; a dry run and then a live run review it.
/// Test: this test. Passes before and after the fix.
#[tokio::test]
async fn live_run_on_a_completed_head_is_still_skipped() {
    let (store, _dir) = fresh_store();
    assert_eq!(next_claim(&store).await, ClaimOutcome::Claimed);
    store
        .complete(OWNER, REPO, PR, HEAD_SHA)
        .await
        .expect("complete");
    let config = hermetic_config();

    let dry = review(
        &config,
        TriggerDecision::ForceDryRun,
        FakeLlm::approves(),
        &store,
    )
    .await;
    assert!(!dry.posted, "a dry run never posts");

    let live = review(
        &config,
        TriggerDecision::ForceLive,
        FakeLlm::approves(),
        &store,
    )
    .await;
    assert!(!live.posted, "the completed head must not be posted again");
    assert_eq!(
        live.error.as_deref(),
        Some("skipped: duplicate of a completed review")
    );
}

// ── A skipped run reports UNKNOWN ───────────────────────────────────────────

/// The webhook drain's pipeline with the PR fetch faked: `review_target_with`
/// and the real `run_review_with`, against a real store. Records each result.
struct RecordingDrain {
    config: ReviewConfig,
    store: Arc<DedupStore>,
    seen: std::sync::Mutex<Vec<ReviewResult>>,
}

#[async_trait]
impl crate::webhook_drain::ReviewPipeline for RecordingDrain {
    async fn review(&self, target: &crate::webhook_drain::ReviewTarget) -> anyhow::Result<()> {
        use crate::pipeline::pr_index::tests::{Registry, two_repo_registry};
        let mut deps = ready_deps(Arc::new(FakeLlm::approves()), None);
        deps.search = Arc::new(Registry::new(Some(two_repo_registry())));
        deps.dedup = Some(Arc::clone(&self.store));
        let run = |config: ReviewConfig, input: ReviewInput, deps: ReviewDeps| async move {
            let mut options = ReviewOptions::new(OptionalContextRequest::default());
            options.pr_source = Some(Arc::new(FakePrSource::new(BODY, &billing_diff())));
            let result = run_review_with(&config, input, deps, options).await.result;
            self.seen.lock().expect("lock").push(result.clone());
            result
        };
        crate::webhook_drain::review_target_with(&self.config, deps, target, run).await
    }
}

/// A `review_requested` delivery for `bobmatnyc/trusty-tools#7`, naming the
/// bot, so the drain's review is a live one.
fn review_requested(delivery_id: &str) -> trusty_common::webhook_relay::RelayDelivery {
    use base64::Engine as _;
    let body = serde_json::json!({
        "action": crate::webhook_drain::REVIEW_ACTION,
        "pull_request": { "number": PR, "head": { "sha": HEAD_SHA } },
        "repository": { "name": "trusty-tools", "owner": { "login": "bobmatnyc" } },
        "requested_reviewer": { "login": hermetic_config().bot_username },
    });
    trusty_common::webhook_relay::RelayDelivery {
        delivery_id: delivery_id.to_string(),
        source: "review".to_string(),
        event: crate::webhook_drain::PR_EVENT.to_string(),
        headers: Default::default(),
        body_b64: base64::engine::general_purpose::STANDARD.encode(body.to_string()),
        provenance: trusty_common::webhook_relay::Provenance {
            algorithm: "hmac-sha256".to_string(),
            key_id: "GITHUB_WEBHOOK_SECRET".to_string(),
            verified: true,
        },
        received_at_unix_ms: 1_700_000_000_000,
        attempts: 0,
    }
}

/// A loopback GitHub API that accepts one review POST.
async fn github_accepting_one_review() -> String {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let api = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let (sock, _) = listener.accept().await.expect("accept");
        let mut sock = BufReader::new(sock);
        let mut length = 0;
        loop {
            let mut line = String::new();
            sock.read_line(&mut line).await.expect("header");
            let line = line.trim().to_ascii_lowercase();
            if let Some(value) = line.strip_prefix("content-length:") {
                length = value.trim().parse().expect("length");
            }
            if line.is_empty() {
                break;
            }
        }
        sock.read_exact(&mut vec![0; length]).await.expect("body");
        let body = r#"{"id":1,"html_url":"http://127.0.0.1/review/1"}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        sock.write_all(reply.as_bytes()).await.expect("write");
        sock.shutdown().await.expect("shutdown");
    });
    api
}

/// Complete the claim for the fixture head through `finalize_review_at`.
async fn complete_an_earlier_run(config: &ReviewConfig, store: &Arc<DedupStore>) {
    let (owner, repo) = ("bobmatnyc", "trusty-tools");
    assert_eq!(
        store.claim(owner, repo, PR, HEAD_SHA).await.expect("claim"),
        ClaimOutcome::Claimed
    );
    let llm = FakeLlm::unparseable_findings();
    let mut reviewed = review(config, TriggerDecision::ForceDryRun, llm, store).await;
    assert_eq!(reviewed.verdict, Verdict::Unknown, "{:?}", reviewed.error);
    (reviewed.owner, reviewed.repo) = (owner.to_string(), repo.to_string());
    let posted = finalize_review_at(
        &github_accepting_one_review().await,
        reviewed,
        config,
        TriggerDecision::ForceLive,
        true,
        false,
        false,
        PostContext {
            owner,
            repo,
            pr: PR,
            head_sha: HEAD_SHA,
            run_mode: RunMode::Cli, // the config's token, not App credentials
            dedup: Some(store),
        },
    )
    .await;
    assert!(posted.posted, "{:?}", posted.error);
    assert_eq!(posted.verdict, Verdict::Unknown);
}

/// A run that does not review reports UNKNOWN.
///
/// Why: a verdict is reported only by a run that reviewed.
/// What: the claim for the head is held, released or completed; a delivery of
/// that head then goes through the real inbox drain. It publishes nothing, is
/// not counted as processed and fails the run. A skipped run also carries
/// `dry_run` and `NoReviewerOutput`.
/// Test: this test.
#[tokio::test]
async fn a_skipped_run_reports_unknown() {
    use trusty_common::webhook_relay::{DrainPolicy, Inbox, drain_once};
    let mut unexpected = Vec::new();
    for (case, error_prefix) in [
        ("claim held", "not reviewed: another review holds"),
        ("claim released", "GitHub token resolution failed"),
        ("claim completed", "skipped: duplicate"),
    ] {
        let (store, dir) = fresh_store();
        let mut config = hermetic_config();
        config.log_dir = dir.path().to_path_buf();
        config.github_token = "fixture-token".to_string();
        let inbox = Inbox::open(dir.path().join("inbox")).expect("inbox");
        let pipeline = Arc::new(RecordingDrain {
            config: config.clone(),
            store: Arc::clone(&store),
            seen: Default::default(),
        });
        let processor = crate::webhook_drain::ReviewProcessor::with_pipeline(pipeline.clone());

        match case {
            "claim held" => {
                let claim = store.claim("bobmatnyc", "trusty-tools", PR, HEAD_SHA);
                assert_eq!(claim.await.expect("claim"), ClaimOutcome::Claimed);
            }
            // No App credentials: the first drain claims, fails and releases.
            "claim released" => {
                inbox.take_ownership(&review_requested("d-1")).expect("own");
                drain_once(&inbox, &processor, DrainPolicy::default()).await;
            }
            _ => complete_an_earlier_run(&config, &store).await,
        }

        inbox.take_ownership(&review_requested("d-2")).expect("own");
        let report = drain_once(&inbox, &processor, DrainPolicy::default()).await;
        assert_eq!(report.processed, 0, "{case}: {report:?}");
        assert_eq!(report.retry_pending, report.scanned, "{case}: {report:?}");

        let result = pipeline.seen.lock().expect("lock").pop().expect("a result");
        let error = result.error.as_deref().unwrap_or_default();
        assert!(error.starts_with(error_prefix), "{case}: {error}");
        assert!(!result.posted, "{case}: nothing is published");
        assert!(crate::run_output::run_is_failure(&result), "{case}");
        if case == "claim completed" {
            assert_eq!(result.verdict, Verdict::Unknown, "{case}");
            assert!(result.dry_run, "{case}");
            assert_eq!(
                result.verdict_status,
                Some(crate::models::VerdictStatus::NoReviewerOutput),
                "{case}"
            );
        }
        if matches!(
            result.verdict,
            Verdict::Approve | Verdict::ApproveWithReservations
        ) {
            unexpected.push((case, result.verdict));
        }
    }
    assert!(
        unexpected.is_empty(),
        "a run that does not review reports UNKNOWN: {unexpected:?}"
    );
}
