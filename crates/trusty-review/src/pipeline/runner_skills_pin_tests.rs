//! Pinned repo skills for a diff file through the whole pipeline (#13456).
//!
//! Why: the unit tests prove the pinned reader's rules; these prove the
//! runner, given `with_pinned_repo_skills`, puts the base-SHA skill in the
//! unified reviewer prompt and in every map-reduce per-file prompt, writes
//! the record into the result, and that a local diff run without the flags
//! is byte-identical to one that asks for no skill at all.
//! What: a local-file diff source, the `hosted_tests` fake Contents API as
//! the `doc_fetcher` seam, and `optional_context_off`'s recording reviewer.
//! Test: `runner_pinned_skill_reaches_the_reviewer_prompt`,
//! `runner_pinned_skill_reaches_every_mapreduce_file_prompt`,
//! `runner_local_diff_without_skills_flags_is_unchanged`,
//! `run_options_without_skills_flags_are_todays_options`.

use std::sync::{Arc, Mutex};

use super::optional_context_off::{
    BillingReviewer, CountingSearch, RecordingLlm, billing_diff, github_input, hermetic_config,
    legacy_caller, mapreduce_diff, render_requests, render_result,
};
use super::*;
use crate::integrations::context::contents_at_ref::DocFetcher;
use crate::pipeline::optional_context::OptionalContextRequest;
use crate::pipeline::repo_skills::hosted_tests::{BASE, Fake};
use crate::pipeline::repo_skills::{RepoSkillsInput, SkillsPin, SkillsReader, run_review_options};

const TOKEN: &str = "ghs_RUNNER_TOKEN_SENTINEL_13456"; // pragma: allowlist secret

/// Collects formatted log output (the `runner_credential_url_tests` pattern).
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("capture lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run a local-file review of `diff` with `options`; the reviewer's requests
/// and the outcome.
async fn review_local(diff: &str, options: ReviewOptions) -> (Vec<(String, String)>, ReviewResult) {
    let (requests, result, _) = review_local_logged(diff, options).await;
    (requests, result)
}

/// [`review_local`] plus every log line at TRACE.
async fn review_local_logged(
    diff: &str,
    options: ReviewOptions,
) -> (Vec<(String, String)>, ReviewResult, String) {
    let capture = Capture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(capture.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    // A current-thread runtime runs every task on this thread.
    let _guard = tracing::subscriber::set_default(subscriber);
    // One file name for every run: the PR title names the diff file.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("billing.diff");
    std::fs::write(&path, diff).expect("write diff");
    let source = DiffSource::LocalFile { path };
    let reviewer = RecordingLlm::new(Arc::new(BillingReviewer));
    let deps = ReviewDeps {
        search: Arc::new(CountingSearch::default()),
        ..ready_deps(reviewer.clone(), None)
    };
    let mut input = github_input(legacy_caller());
    input.diff_source = source;
    let outcome = run_review_with(&hermetic_config(), input, deps, options).await;
    let logs = String::from_utf8(capture.0.lock().expect("capture lock").clone());
    let logs = logs.expect("utf8 log output");
    (reviewer.requests(), outcome.result, logs)
}

fn pinned(fake: Arc<Fake>) -> ReviewOptions {
    let pin = SkillsPin::new("acme/billing", BASE).with_token(Ok(TOKEN.to_string()));
    let mut options = ReviewOptions::default().with_pinned_repo_skills(pin);
    options.doc_fetcher = Some(fake as Arc<dyn DocFetcher>);
    options
}

fn billing_skill() -> Arc<Fake> {
    let fake = Fake::default().config(&["billing-checks"]);
    Arc::new(fake.skill("billing-checks", "BASE-RULE: flag unchecked arithmetic."))
}

/// Criteria 4, 5 and 10: the skill read at the given SHA reaches the
/// unified reviewer's system prompt, the result's record and its body; the
/// token reaches none of the output.
#[tokio::test]
async fn runner_pinned_skill_reaches_the_reviewer_prompt() {
    let fake = billing_skill();
    let (requests, result, logs) = review_local_logged(&billing_diff(), pinned(fake.clone())).await;
    assert!(
        logs.contains("repo review skills resolved"),
        "logs captured: {logs}"
    );
    assert!(!logs.contains(TOKEN), "token in the log");
    let system = &requests.first().expect("a reviewer call").0;
    assert!(system.contains("BASE-RULE"), "{system}");
    assert!(fake.calls().iter().all(|(_, sha)| sha == BASE));
    let record = result.repo_skills.as_ref().expect("record");
    assert_eq!((record.base_sha.as_str(), record.fork), (BASE, false));
    assert_eq!(record.loaded.len(), 1);
    assert!(
        result
            .review_body
            .contains("- loaded `billing-checks` (sha256 ")
    );
    let rendered = render_result(&result) + &render_requests(&requests);
    assert!(!rendered.contains(TOKEN));
}

/// Criterion 5: on the map-reduce path every per-file reviewer call carries
/// the block.
#[tokio::test]
async fn runner_pinned_skill_reaches_every_mapreduce_file_prompt() {
    let (requests, result) = review_local(&mapreduce_diff(), pinned(billing_skill())).await;
    assert!(
        result.review_body.contains("Map-reduce review:"),
        "map-reduce path"
    );
    let chunks: Vec<&String> = requests
        .iter()
        .filter(|(_, user)| user.contains("## Unified diff"))
        .map(|(system, _)| system)
        .collect();
    assert!(chunks.len() > 1, "several chunk prompts: {}", chunks.len());
    for system in chunks {
        assert!(system.contains("BASE-RULE"), "{system}");
    }
}

/// Criterion 9 end to end: no config is no block and no notice, and the
/// record says "checked, none configured".
#[tokio::test]
async fn runner_pinned_without_config_has_no_block_and_no_notice() {
    let (requests, result) = review_local(
        &billing_diff(),
        pinned(Arc::new(Fake::default().readable())),
    )
    .await;
    let system = &requests.first().expect("a reviewer call").0;
    assert!(!system.contains("Repository review skills"), "{system}");
    assert!(!result.review_body.contains("Repository review skills"));
    assert!(
        result
            .repo_skills
            .as_ref()
            .is_some_and(|r| r.none_configured)
    );
}

/// Criterion 3: the real `run` builder with no `--skills-*` flags returns
/// today's options — the cwd's git root, the checkout reader, no pin.
#[tokio::test]
async fn run_options_without_skills_flags_are_todays_options() {
    let request = OptionalContextRequest::default();
    let options = run_review_options(&hermetic_config(), None, None, request).await;
    assert_eq!(options.repo_skills, Some(RepoSkillsInput::from_cwd()));
    assert_eq!(options.repo_skills_reader, SkillsReader::Checkout);
    assert!(options.repo_skills_pin.is_none());
}

/// Criterion 7: a malformed flag value gives a refused pin through the
/// Contents API reader, with no token resolved and no checkout.
#[tokio::test]
async fn run_options_with_malformed_skills_flags_resolve_no_token() {
    let request = OptionalContextRequest::default();
    let options = run_review_options(&hermetic_config(), Some("acme"), Some(BASE), request).await;
    let pin = options.repo_skills_pin.as_ref().expect("a pin");
    assert!(format!("{pin:?}").contains("refused"), "{pin:?}");
    assert_eq!(options.repo_skills_reader, SkillsReader::ContentsAtRef);
    assert_eq!(
        options.repo_skills,
        Some(RepoSkillsInput::from_repo_config(None))
    );
}

/// Criterion 3: a local diff reviewed with the options the real builder
/// returns without the flags sends the same prompts and returns the same
/// JSON as a review that asks for no skill at all.
#[tokio::test]
async fn runner_local_diff_without_skills_flags_is_unchanged() {
    let request = OptionalContextRequest::default();
    let built = run_review_options(&hermetic_config(), None, None, request).await;
    let (with_requests, with_result) = review_local(&billing_diff(), built).await;
    let (bare_requests, bare_result) =
        review_local(&billing_diff(), ReviewOptions::default()).await;
    assert_eq!(
        render_requests(&with_requests),
        render_requests(&bare_requests)
    );
    assert_eq!(render_result(&with_result), render_result(&bare_result));
    assert!(with_result.repo_skills.is_none());
}
