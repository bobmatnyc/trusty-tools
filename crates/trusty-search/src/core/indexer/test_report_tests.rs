//! Tests for the test-report rule and the conceptual weights (#12809).
//!
//! What: the definition, the two factors in isolation, and the hybrid pipeline
//! over a fixture whose vector ranking is fixed, so both lanes are known.
//! Pipeline tests are `parallel` because one `serial` test installs another
//! folder list.
//! Test: this module.

use super::*;
use crate::core::chunker::RawChunk;
use crate::core::classifier::QueryClassifier;
use crate::core::embed::Embedder;
use crate::core::indexer::{SearchQuery, SearchStage};
use crate::core::search::rrf::{rrf_fuse, RRF_K};
use crate::core::store::{UsearchStore, VectorStore};
use async_trait::async_trait;

const QUERY: &str = "how non-comment lines are counted for the source file size cap";
const ROOT: &str = "/tmp/test-12809";
const REPORT: &str = "docs/test-reports/run-2026-05-22.md";
const SOURCE: &str = "src/cap.rs";
const SOURCE_TEXT: &str = "fn count_lines() {} // lines counted for size cap";

const ALL_INTENTS: [QueryIntent; 6] = [
    QueryIntent::Definition,
    QueryIntent::Usage,
    QueryIntent::Conceptual,
    QueryIntent::BugDebt,
    QueryIntent::Keyword,
    QueryIntent::Unknown,
];
const ALL_MODES: [SearchMode; 4] = [
    SearchMode::Code,
    SearchMode::Text,
    SearchMode::Data,
    SearchMode::All,
];

fn is_report(rel: &str) -> bool {
    ReportDirs::default().is_report(rel)
}

fn close(got: f32, want: f32) -> bool {
    (got - want).abs() < 1e-6
}

// --- definition ---

#[test]
fn each_condition_alone_is_not_enough() {
    assert!(is_report(REPORT));
    for miss in [
        "docs/guides/run-2026-05-22.md",         // no listed folder
        "docs/reports/run-2026-05-22.md",        // plain `reports`
        "docs/test-reports/overview.md",         // no date: stays untouched
        "docs/test-reports/2026-05-22/notes.md", // date only in a folder
        "docs/test-reports/run-2026-05-22.rs",   // code file
        "docs/test-reports/run-2026-05-22",      // no extension
        "run-2026-05-22.md",                     // no folder
        "test-reports-2026-05-22.md",            // the name only in the file
    ] {
        assert!(!is_report(miss), "{miss}");
    }
}

#[test]
fn folder_names_match_whole_at_any_depth_ignoring_case_and_underscore() {
    for dir in [
        "test-reports",
        "a/b/test-results",
        "test-results/2026/may",
        "x/Regression_Testing/y",
        "TEST_REPORTS",
    ] {
        assert!(is_report(&format!("{dir}/r-2026-05-22.md")), "{dir}");
    }
    for dir in ["my-test-reports", "test-reports-old", "testreports", "test"] {
        assert!(!is_report(&format!("{dir}/r-2026-05-22.md")), "{dir}");
    }
    let own = ReportDirs::checked(&["Perf_Runs", "perf-runs"]).expect("valid");
    assert!(own.is_report("perf-runs/r-2026-05-22.md"));
    assert!(!own.is_report(REPORT), "a given list replaces the default");
    let off = ReportDirs::checked(&[]).expect("valid");
    assert!(
        !off.is_report(REPORT),
        "an empty list switches the rule off"
    );
}

#[test]
fn every_prose_extension_matches_in_any_case() {
    for ext in ["md", "mdx", "rst", "adoc", "txt", "MD", "Txt"] {
        assert!(is_report(&format!("test-reports/r-2026-05-22.{ext}")));
    }
    for ext in ["html", "json", "yaml", "py", "log", "markdown"] {
        assert!(!is_report(&format!("test-reports/r-2026-05-22.{ext}")));
    }
}

#[test]
fn a_date_needs_valid_parts_and_no_digit_beside_it() {
    for name in [
        "2026-05-22",
        "v0.8.1-1900-01-01",
        "a2099-12-31b",
        "1-2026-02-31",
        "12026-05-22 2026-05-22",
        "é2026-05-22é",
    ] {
        assert!(has_date(name), "{name}");
    }
    for name in [
        "12026-05-22",
        "2026-05-221",
        "1899-05-22",
        "2100-05-22",
        "2026-00-22",
        "2026-13-22",
        "2026-05-00",
        "2026-05-32",
        "2026-5-22",
        "20260522",
        "2026_05_22",
        "20x6-05-22",
        "",
    ] {
        assert!(!has_date(name), "{name}");
    }
}

/// The tracked files of this repository at `e48ef1aa6d`, section 4 of the rule.
#[test]
fn the_repository_reports_match_and_its_undated_documents_do_not() {
    let search = [
        "baseline-performance-2026-05-22",
        "open-mpm-baseline-2026-05-25",
        "search-perf-2026-05-12",
        "synthetic-corpus-baseline-2026-05-25",
        "v0.8.1-2026-05-25",
        "v0.8.3-2026-05-25",
        "v0.9.0-2026-05-25",
        "v0.9.1-2026-05-25",
        "v0.9.2-2026-05-25",
        "v0.10.0-2026-05-25",
        "v0.11.0-2026-05-26",
        "v0.12.1-2026-05-26",
        "v0.13.1-2026-05-27",
        "v0.14.0-stage1-cert-2026-05-27",
        "v0.17.0-stage-1-minimal-cert-2026-05-27",
        "v0.18.0-redb-cap-reduction-cert-2026-05-28",
        "v0.20.4-2026-05-31",
        "v0.24.1-2026-06-09",
    ];
    let mut reports: Vec<String> = search
        .iter()
        .map(|n| format!("docs/trusty-search/regression-testing/{n}.md"))
        .collect();
    for path in [
        "docs/trusty-analyze/regression-testing/v0.5.1-2026-06-09.md",
        "docs/trusty-memory/regression-testing/v0.15.0-2026-06-09.md",
        "docs/trusty-memory/regression-testing/v0.35.1-palace-backup-restore-2026-10-12.md",
    ] {
        reports.push(path.to_string());
    }
    assert_eq!(reports.len(), 21);
    for path in &reports {
        assert!(is_report(path), "{path}");
    }
    for path in [
        "trusty-analyze/regression-testing/README.md",
        "trusty-analyze/regression-testing/current.md",
        "trusty-assistants/regression-testing/PERFORMANCE.md",
        "trusty-assistants/regression-testing/README.md",
        "trusty-assistants/regression-testing/bakeoff-comparison.md",
        "trusty-assistants/regression-testing/baseline.md",
        "trusty-code/regression-testing/README.md",
        "trusty-memory/regression-testing/README.md",
        "trusty-memory/regression-testing/current.md",
        "trusty-review/regression-testing/README.md",
        "trusty-search/regression-testing/CI-GATE-PLAN.md",
        "trusty-search/regression-testing/README.md",
        "trusty-search/regression-testing/current.md",
    ] {
        assert!(!is_report(&format!("docs/{path}")), "{path}");
    }
}

#[test]
#[serial_test::parallel]
fn folders_above_the_index_root_never_count() {
    let mut idx = CodeIndexer::new("roots", "/tmp/test-reports/repo");
    idx.set_additional_roots(vec!["/tmp/test-results/other".into()]);
    let factor = |p: &str| idx.document_multiplier(p, &QueryIntent::Conceptual, SearchMode::All);
    for plain in [
        "docs/r-2026-05-22.md",
        "@root1/docs/r-2026-05-22.md",
        // Absolute stored paths, written before #402.
        "/tmp/test-reports/repo/docs/r-2026-05-22.md",
        "/tmp/test-results/other/r-2026-05-22.md",
        "/tmp/elsewhere/test-reports/r-2026-05-22.md",
    ] {
        assert_eq!(factor(plain), 1.0, "{plain}");
    }
    for report in [
        "test-reports/r-2026-05-22.md",
        "@root1/test-reports/r-2026-05-22.md",
        "/tmp/test-reports/repo/test-reports/r-2026-05-22.md",
        "/tmp/test-results/other/test-reports/r-2026-05-22.md",
    ] {
        assert_eq!(factor(report), REPORT_FACTOR, "{report}");
    }
}

// --- factors ---

/// The rule fires for `Conceptual` + `All` alone; every other pair keeps the
/// mode's document factor exactly.
#[test]
#[serial_test::parallel]
fn only_conceptual_all_halves_a_report() {
    let idx = CodeIndexer::new("scope", ROOT);
    for intent in ALL_INTENTS {
        for mode in ALL_MODES {
            let (document, _) = docs_penalty::doc_score_penalty(REPORT, mode);
            let hits = intent == QueryIntent::Conceptual && mode == SearchMode::All;
            let want = if hits { REPORT_FACTOR } else { document };
            let got = idx.document_multiplier(REPORT, &intent, mode);
            assert_eq!(got, want, "{intent:?} {mode:?}");
        }
    }
    let undated = "docs/test-reports/overview.md";
    let got = idx.document_multiplier(undated, &QueryIntent::Conceptual, SearchMode::All);
    assert_eq!(got, 1.0, "an undated file in the folder is untouched");
}

fn result_row(file: &str, content: &str) -> CodeChunk {
    let raw = raw_chunk(file, content);
    let roots = crate::core::index_roots::IndexRoots::new(ROOT.into(), Vec::new());
    super::super::raw_to_code_chunk(&raw, 1.0, "test", None, &roots)
}

/// The table in section 2.3 of the rule, then the same through a real row.
#[test]
#[serial_test::parallel]
fn a_report_takes_the_stronger_of_report_and_archive_factor() {
    for (archive_factor, total) in [(1.0, 0.5), (0.7, 0.5), (0.3, 0.3), (0.1, 0.1)] {
        let got = REPORT_FACTOR * archive_rest(archive_factor);
        assert!(close(got, total), "archive {archive_factor}: {got}");
    }
    let idx = CodeIndexer::new("archive", ROOT);
    let total = |file: &str, body: &str, intent: &QueryIntent, mode| {
        let row = result_row(file, body);
        let (rest, reason) = idx.archive_multiplier(&row, intent, mode, &mut MarkerCache::new());
        (idx.document_multiplier(file, intent, mode) * rest, reason)
    };
    let (all, con) = (SearchMode::All, QueryIntent::Conceptual);
    let label = Some("annotation:@deprecated".to_string());
    let (score, reason) = total(REPORT, "@deprecated", &con, all);
    assert!(close(score, 0.3), "not 0.15: {score}");
    assert_eq!(reason, label, "the label is unchanged");
    // No report, or no rule: the archive factor stays whole.
    let (score, reason) = total("docs/a.md", "@deprecated", &con, all);
    assert!(close(score, 0.3), "{score}");
    assert_eq!(reason, label);
    let (score, _) = total(REPORT, "@deprecated", &con, SearchMode::Text);
    assert!(close(score, 0.3), "{score}");
    assert_eq!(total(REPORT, "text", &con, all), (0.5, None));
}

/// #12809 weights: a file at meaning rank 1 alone against one at meaning rank
/// 35 and word rank 4. At 0.8/0.2 the first won (0.01311 against 0.01155).
#[test]
fn conceptual_weights_favour_a_file_both_lanes_find() {
    let (alpha, beta, kg_first) = QueryIntent::Conceptual.weights();
    assert_eq!((alpha, beta, kg_first), (0.7, 0.3, false));
    let mut vector: Vec<(String, f32)> = (1..=40).map(|r| (format!("v{r}"), 1.0)).collect();
    let mut words: Vec<(String, f32)> = (1..=4).map(|r| (format!("w{r}"), 1.0)).collect();
    vector[34].0 = "both".to_string();
    words[3].0 = "both".to_string();
    let fused = rrf_fuse(&vector, &words, alpha, beta, RRF_K, 40);
    let score = |id: &str| fused.iter().find(|(i, _)| i == id).expect("fused").1;
    assert!((score("v1") - 0.01148).abs() < 1e-5);
    assert!((score("both") - 0.01206).abs() < 1e-5);
}

// --- pipeline ---

/// Reports sit nearest to the query, the source file further away.
struct FixedEmbedder;

impl FixedEmbedder {
    fn vector_for(text: &str) -> Vec<f32> {
        if text.contains("fn count_lines") {
            vec![0.6, 0.8]
        } else {
            vec![1.0, 0.0]
        }
    }
}

#[async_trait]
impl Embedder for FixedEmbedder {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        Ok(Self::vector_for(text))
    }
    async fn embed_batch(&self, texts: &[&str]) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(texts.iter().map(|t| Self::vector_for(t)).collect())
    }
    fn dimension(&self) -> usize {
        2
    }
}

fn raw_chunk(file: &str, content: &str) -> RawChunk {
    RawChunk {
        id: format!("{file}:1:1"),
        file: file.to_string(),
        start_line: 1,
        end_line: 1,
        content: content.to_string(),
        function_name: None,
        language: None,
        chunk_type: crate::core::chunker::ChunkType::Code,
        calls: Vec::new(),
        inherits_from: Vec::new(),
        chunk_depth: 0,
        parent_chunk_id: None,
        child_chunk_ids: Vec::new(),
        nlp_keywords: Vec::new(),
        nlp_code_refs: Vec::new(),
        virtual_terms: Vec::new(),
    }
}

/// An index over `documents`, each repeating the query, plus one source file.
async fn index_with(documents: &[&str]) -> CodeIndexer {
    assert_eq!(QueryClassifier::classify(QUERY), QueryIntent::Conceptual);
    let embedder: Arc<dyn Embedder> = Arc::new(FixedEmbedder);
    let store: Arc<dyn VectorStore> = Arc::new(UsearchStore::new(2).expect("usearch"));
    let idx = CodeIndexer::new("report-12809", ROOT).with_components(embedder, store);
    for file in documents {
        idx.add_chunk(raw_chunk(file, QUERY)).await.expect("add");
    }
    idx.add_chunk(raw_chunk(SOURCE, SOURCE_TEXT))
        .await
        .expect("add");
    idx
}

/// The page as `(stored path, score)`.
async fn page(
    idx: &CodeIndexer,
    top_k: usize,
    mode: SearchMode,
    stage: Option<SearchStage>,
) -> Vec<(String, f32)> {
    let query = SearchQuery {
        text: QUERY.to_string(),
        top_k,
        expand_graph: false,
        mode,
        stage,
        ..Default::default()
    };
    idx.search(&query)
        .await
        .expect("search")
        .into_iter()
        .map(|c| (c.path.unwrap_or(c.file), c.score))
        .collect()
}

fn score_of(page: &[(String, f32)], file: &str) -> Option<f32> {
    page.iter().find(|(f, _)| f == file).map(|(_, s)| *s)
}

/// #12809 regression: a report that repeats the query led both lanes and
/// ranked above the source file that answers it.
#[tokio::test]
#[serial_test::parallel]
async fn a_report_that_repeats_the_query_ranks_below_the_source() {
    let idx = index_with(&[REPORT]).await;
    let page = page(&idx, 10, SearchMode::All, None).await;
    let files: Vec<&str> = page.iter().map(|(f, _)| f.as_str()).collect();
    assert_eq!(files, [SOURCE, REPORT]);
}

/// The factor acts before the page is cut: three reports fill a page of two,
/// and the source file still reaches it.
#[tokio::test]
#[serial_test::parallel]
async fn a_source_below_a_page_of_reports_reaches_the_page() {
    let reports = [
        "test-results/a-2026-05-01.md",
        "test-results/b-2026-05-02.md",
        "test-results/c-2026-05-03.md",
    ];
    let idx = index_with(&reports).await;
    let page = page(&idx, 2, SearchMode::All, None).await;
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].0, SOURCE, "{page:?}");
}

/// The same text under an undated name in the same folder keeps its lead.
#[tokio::test]
#[serial_test::parallel]
async fn an_undated_file_in_a_report_folder_keeps_its_rank() {
    let undated = "docs/test-reports/overview.md";
    let idx = index_with(&[undated]).await;
    let page = page(&idx, 10, SearchMode::All, None).await;
    assert_eq!(page[0].0, undated, "{page:?}");
}

/// Word-only and graph search take the factor; semantic search does not.
#[tokio::test]
#[serial_test::parallel]
async fn the_rule_applies_to_every_stage_but_semantic() {
    let idx = index_with(&[REPORT]).await;
    for stage in [SearchStage::Lexical, SearchStage::Graph] {
        let page = page(&idx, 10, SearchMode::All, Some(stage.clone())).await;
        assert_eq!(page[0].0, SOURCE, "{stage:?}: {page:?}");
    }
    let page = page(&idx, 10, SearchMode::All, Some(SearchStage::Semantic)).await;
    assert_eq!(page[0].0, REPORT, "{page:?}");
    assert!(page[0].1 > 0.99, "the raw similarity: {page:?}");
}

/// A named `text` keeps the report's full score. For a named `code` the report
/// may take either factor, never both; #14332 decides which.
#[tokio::test]
#[serial_test::parallel]
async fn a_named_mode_never_stacks_the_factors() {
    let idx = index_with(&[REPORT]).await;
    let text = page(&idx, 10, SearchMode::Text, None).await;
    let full = score_of(&text, REPORT).expect("text mode returns the report");
    let all = page(&idx, 10, SearchMode::All, None).await;
    let halved = score_of(&all, REPORT).expect("all mode returns the report");
    assert!(close(halved, full * REPORT_FACTOR), "{halved} of {full}");
    let code = page(&idx, 10, SearchMode::Code, None).await;
    if let Some(got) = score_of(&code, REPORT) {
        assert!(got >= full * 0.1 - 1e-6, "both factors: {got} of {full}");
    }
}

/// The archive step in the pipeline does not multiply on top: a deprecated
/// report scores 0.3 in total, as it does in `text` mode where the rule is off.
#[tokio::test]
#[serial_test::parallel]
async fn a_deprecated_report_is_not_penalised_twice() {
    let idx = index_with(&[]).await;
    let body = format!("{QUERY} @deprecated");
    idx.add_chunk(raw_chunk(REPORT, &body)).await.expect("add");
    let text = page(&idx, 10, SearchMode::Text, None).await;
    let archived = score_of(&text, REPORT).expect("text mode returns the report");
    let all = page(&idx, 10, SearchMode::All, None).await;
    let got = score_of(&all, REPORT).expect("all mode returns the report");
    assert!(
        close(got, archived),
        "{got}, archive factor alone {archived}"
    );
}

/// Restores the default list when the test ends, also on a panic.
struct RestoreDefault;

impl Drop for RestoreDefault {
    fn drop(&mut self) {
        install_dirs(ReportDirs::default());
    }
}

#[tokio::test]
#[serial_test::serial]
async fn an_installed_list_replaces_the_default_and_an_empty_one_switches_off() {
    let _restore = RestoreDefault;
    let own = "docs/perf-runs/run-2026-05-22.md";
    let idx = index_with(&[own, REPORT]).await;
    install_dirs(ReportDirs::checked(&["perf-runs"]).expect("valid"));
    let listed = page(&idx, 10, SearchMode::All, None).await;
    assert_eq!(listed[0].0, REPORT, "no longer listed: {listed:?}");
    assert_eq!(listed[2].0, own, "listed: {listed:?}");
    install_dirs(ReportDirs::checked(&[]).expect("valid"));
    let off = page(&idx, 10, SearchMode::All, None).await;
    assert_eq!(off[2].0, SOURCE, "switched off: {off:?}");
}
