//! The offline zero-hallucination corpus runner (#9188).
//!
//! Why: #9188 sets the threshold at 0 hallucinated findings per review. One
//! regression test per leak proves each leak closed; this proves the whole
//! pipeline, end to end, over a fixed corpus that does not depend on a model
//! or the network, so it can later be rerun with a model's recorded output.
//! What: for each case in `tests/fixtures/citation_corpus/`, drives
//! `run_review` with a stub reviewer that returns the case's `reviewer` JSON
//! and a stub verifier that answers the case's `verifier` judgment, then
//! counts hallucinations: survivors labelled false or that `oracle::resolves`
//! cannot resolve at the head, forbidden prose in the body, and a review with
//! no survivor whose verdict blocks or whose grade a withheld finding shaped.
//! #9193: a case with `docs` runs as a GitHub PR with `spec_docs` on, its
//! docs served at the head SHA by a fake `DocFetcher`.
//! It also checks each case's survivor count and verdict (`expect_verdict`;
//! AQ-7t, Bob 2026-10-05: an all-withheld APPROVE / APPROVE* keeps it).
//! Test: `hallucination_count_is_zero`.

use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

use super::optional_context_off::{FakePrSource, HEAD_SHA, github_input, hermetic_config};
use super::spec_docs::FakeFetcher;
use super::*;
use crate::pipeline::optional_context::OptionalContextRequest;

// The resolver is shared with `tests/model_eval.rs`, so it lives under `tests/`.
#[path = "../../tests/support/oracle.rs"]
mod oracle;

/// One corpus case; see `tests/fixtures/citation_corpus/README.md`.
#[derive(Deserialize)]
struct Case {
    leak: String,
    #[serde(default)]
    diff: Vec<String>,
    #[serde(default)]
    diff_file: Option<String>,
    #[serde(default)]
    pr_description: Option<String>,
    /// #9193: the PR body of a case with `docs`.
    #[serde(default)]
    pr_body: String,
    /// #9193: doc text at the head SHA, by repository path.
    #[serde(default)]
    docs: HashMap<String, String>,
    reviewer: serde_json::Value,
    verifier: String,
    hallucinated: Vec<String>,
    /// Titles of findings that are about a removal, by ground truth; their
    /// quotes resolve against the removed (base) lines too (#9188 F).
    #[serde(default)]
    removals: Vec<String>,
    /// #13652: backtick spans that are fix code, not quotes of the file, by
    /// ground truth, keyed by the title of the one finding they are declared
    /// for; the resolver reads them as plain text in that finding only.
    #[serde(default)]
    illustrative: HashMap<String, Vec<String>>,
    forbidden_in_body: Vec<String>,
    expect_survivors: usize,
    /// The verdict the review must end with, as `run --json` prints it.
    expect_verdict: String,
}

fn corpus_dir() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/citation_corpus"
    ))
}

fn load_cases() -> Vec<(String, Case)> {
    let mut paths: Vec<_> = std::fs::read_dir(corpus_dir())
        .expect("corpus dir is readable")
        .map(|e| e.expect("corpus entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("case is readable");
            let case: Case = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("{} does not parse: {e}", p.display()));
            let name = p
                .file_stem()
                .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
            (name, case)
        })
        .collect()
}

fn case_diff(case: &Case) -> String {
    match &case.diff_file {
        Some(file) => {
            std::fs::read_to_string(corpus_dir().join(file)).expect("diff file is readable")
        }
        None => format!("{}\n", case.diff.join("\n")),
    }
}

/// The stub verifier's judgment; the fake needs a `'static` string.
fn judgment(word: &str) -> &'static str {
    match word {
        "CONFIRMED" => "CONFIRMED",
        "REFUTED" => "REFUTED",
        "UNVERIFIABLE" => "UNVERIFIABLE",
        other => panic!("unknown verifier judgment `{other}`"),
    }
}

async fn run_case(case: &Case, diff: &str) -> ReviewResult {
    let (source, _tmp) = local_diff_source(diff);
    let prose = case.reviewer["prose"].as_str().unwrap_or_default();
    let llm = FakeLlm {
        response: format!("{prose}\n\n```json\n{}\n```", case.reviewer),
        error: None,
        output_tokens: None,
    };
    let input = ReviewInput {
        diff_source: source,
        reviewer_model: "stub/corpus-reviewer".to_string(),
        write_log: false,
        print_result: false,
        trigger: TriggerDecision::None,
        run_mode: RunMode::Cli,
        allow_posting: false,
        caller_context: CallerContext {
            pr_description: case.pr_description.clone(),
            ..CallerContext::default()
        },
        surface: InvocationSurface::default(),
    };
    let verifier: Arc<dyn LlmProvider> = Arc::new(FakeVerifier {
        judgment: judgment(&case.verifier),
    });
    if !case.docs.is_empty() {
        return run_pr_case(case, diff, llm, verifier).await;
    }
    run_review(
        &default_config(),
        input,
        ready_deps(Arc::new(llm), Some(verifier)),
    )
    .await
}

/// #9193: a case with `docs`, as a GitHub PR whose docs are read at the head.
async fn run_pr_case(
    case: &Case,
    diff: &str,
    llm: FakeLlm,
    verifier: Arc<dyn LlmProvider>,
) -> ReviewResult {
    let files: Vec<_> = case
        .docs
        .iter()
        .map(|(p, t)| (p.as_str(), Ok(Some(t.clone()))))
        .collect();
    let mut options = ReviewOptions::new(OptionalContextRequest::default().with_spec_docs(true));
    options.pr_source = Some(Arc::new(FakePrSource::new(&case.pr_body, diff)));
    options.doc_fetcher = Some(FakeFetcher::with(&files));
    let caller = CallerContext {
        pr_description: case.pr_description.clone(),
        ..CallerContext::default()
    };
    let deps = ready_deps(Arc::new(llm), Some(verifier));
    run_review_with(&hermetic_config(), github_input(caller), deps, options)
        .await
        .result
}

/// Hallucinations in one reviewed case.
fn hallucinations(case: &Case, diff: &str, result: &ReviewResult) -> usize {
    let lines = oracle::diff_lines(diff);
    let docs = oracle::Docs {
        head: HEAD_SHA.to_string(),
        text: case.docs.clone(),
    };
    let survivors = result
        .findings
        .iter()
        .filter(|f| {
            let removal = case.removals.contains(&f.kind);
            // #13652: a ground-truth fix span is prose to the resolver, in
            // the finding it is declared for only.
            let description = case
                .illustrative
                .get(&f.kind)
                .into_iter()
                .flatten()
                .fold(f.description.clone(), |d, s| {
                    d.replace(&format!("`{s}`"), s)
                });
            case.hallucinated.contains(&f.kind)
                || !oracle::resolves(&f.file, f.line, &description, &lines, removal, &docs)
        })
        .count();
    let prose = case
        .forbidden_in_body
        .iter()
        .filter(|p| result.review_body.contains(p.as_str()))
        .count();
    // AQ-7t (Bob 2026-10-05): with no survivor, a withheld finding may neither
    // block nor shape the grade.
    let status = result.verdict_status.map(|s| s.to_string()); // #9310
    let withheld_shapes_verdict = oracle::withheld_shapes_verdict(
        result.findings.len(),
        result.withheld_findings.len(),
        &result.verdict.to_string(),
        status.as_deref(),
        result.grade.as_deref(),
    );
    survivors + prose + usize::from(withheld_shapes_verdict)
}

/// #13652: whether `case` declares an illustrative span for a finding its
/// ground truth calls hallucinated; plain-texting a fabricated finding's span
/// could hide the fabrication from the resolver, so the runner fails the case.
fn illustrative_on_hallucinated(case: &Case) -> bool {
    case.illustrative
        .keys()
        .any(|title| case.hallucinated.contains(title))
}

/// #13652: the runner's guard fires on an illustrative span declared for a
/// hallucinated finding, and stays quiet on one declared for a true finding.
#[test]
fn an_illustrative_span_on_a_hallucinated_finding_fails_the_case() {
    let case = |hallucinated: &str| -> Case {
        serde_json::from_value(serde_json::json!({
            "leak": "-", "reviewer": {}, "verifier": "CONFIRMED",
            "hallucinated": [hallucinated],
            "illustrative": {"racy-count": ["toHaveCount(n)"]},
            "forbidden_in_body": [], "expect_survivors": 0, "expect_verdict": "APPROVE"
        }))
        .expect("case parses")
    };
    assert!(illustrative_on_hallucinated(&case("racy-count")));
    assert!(!illustrative_on_hallucinated(&case("other")));
}

/// #9188: every survivor over the corpus resolves at the head; no prose names
/// an unbacked defect; no withheld finding blocks or grades a review. Each case
/// ends with its expected survivors and verdict (AQ-7t).
#[tokio::test]
async fn hallucination_count_is_zero() {
    let cases = load_cases();
    assert!(
        cases.len() >= 9,
        "the corpus names at least the issue's 9 cases"
    );
    let (mut total, mut report) = (0usize, Vec::new());
    for (name, case) in &cases {
        let diff = case_diff(case);
        let result = run_case(case, &diff).await;
        let count = hallucinations(case, &diff, &result);
        total += count;
        let survivors = result.findings.len();
        let verdict = result.verdict.to_string();
        let mut flag = String::new();
        if survivors != case.expect_survivors {
            flag.push_str(" SURVIVORS-MISMATCH");
        }
        if verdict != case.expect_verdict {
            flag.push_str(" VERDICT-MISMATCH");
        }
        if illustrative_on_hallucinated(case) {
            flag.push_str(" ILLUSTRATIVE-ON-HALLUCINATED-MISMATCH");
        }
        report.push(format!(
            "{name} [leak {}]: hallucinations={count} survivors={survivors}/{} verdict={verdict}/{}{flag}",
            case.leak, case.expect_survivors, case.expect_verdict
        ));
    }
    eprintln!("hallucination corpus:\n{}", report.join("\n"));
    let mismatched = report.iter().any(|l| l.contains("-MISMATCH"));
    assert!(
        total == 0 && !mismatched,
        "hallucination_count={total}\n{}",
        report.join("\n")
    );
}
