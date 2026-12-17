//! The second evidence lookup (#13630): the 2026-12-16 benchmark's four
//! arm C misses as regression cases, offline and deterministic.
//!
//! Each case gives the question, the lines the failing run cited before it
//! answered, and the answer key. The test asks one thing: does the follow-up
//! lookup serve text that holds the key? Three misses are recovered, each by
//! its best window; `llama2-q5` is not (see its `why`).
//!
//! The fixture cases run everywhere. The full-text cases run when
//! `TRUSTY_SUMMARIZER_BENCH_TEXT` names the benchmark's `downloads/text`
//! directory (git-ignored there); without it they print why they did not run.

use std::path::{Path, PathBuf};

use trusty_summarizer::followup::{FollowUpOptions, follow_up, key_terms};
use trusty_summarizer::open::Reader;
use trusty_summarizer::tokens::estimate_tokens;
use trusty_summarizer::{BackendRegistry, Config, Converters, Error, Span};

/// One benchmark miss.
struct Case {
    qid: &'static str,
    question: &'static str,
    key: &'static str,
    /// Fixture file, its cited lines and the line holding the answer.
    fixture: &'static str,
    fixture_cited: &'static [(usize, usize)],
    fixture_evidence: usize,
    /// Benchmark text file, its cited lines and the line holding the answer.
    full: &'static str,
    full_cited: &'static [(usize, usize)],
    full_evidence: usize,
    /// Whether the cited lines already hold the key.
    cited_has_key: bool,
    /// Whether the follow-up serves the answer line.
    recovered: bool,
    why: &'static str,
}

const CASES: &[Case] = &[
    Case {
        qid: "rfc6749-q5",
        question: "Who edited the initial OAuth 2.0 protocol specification, based on OAuth 1.0 and OAuth WRAP?",
        key: "Recordon",
        fixture: "rfc6749.txt",
        fixture_cited: &[(1, 34)],
        fixture_evidence: 41,
        full: "rfc6749.txt.txt",
        // The run read the front matter, 1-113, and answered the RFC's editor.
        full_cited: &[(1, 113)],
        full_evidence: 4154,
        cited_has_key: false,
        recovered: true,
        why: "every key term, `wrap` and `edit` rare, sits in Appendix C's first three lines",
    },
    Case {
        qid: "gpt3-q2",
        question: "What is the size of the Common Crawl data after filtering?",
        key: "570GB",
        fixture: "gpt3.txt",
        fixture_cited: &[(6, 10), (15, 17)],
        fixture_evidence: 23,
        full: "gpt3.pdf.txt",
        // find "Common Crawl", ten hits with one line of context.
        full_cited: &[
            (93, 95),
            (243, 245),
            (376, 380),
            (385, 387),
            (422, 424),
            (455, 457),
            (728, 730),
            (1505, 1507),
            (1600, 1602),
        ],
        full_evidence: 393,
        cited_has_key: false,
        recovered: true,
        why: "`CommonCrawl` counts as `common` + `crawl`, so 391-393 holds five of six terms",
    },
    Case {
        qid: "rfc3849-q2",
        question: "Which registry allocated the unicast prefix for documentation?",
        key: "APNIC",
        fixture: "rfc3849.txt",
        // The run answered from the summary; it cited no lines.
        fixture_cited: &[],
        fixture_evidence: 27,
        full: "rfc3849.docx.txt",
        full_cited: &[],
        full_evidence: 27,
        cited_has_key: false,
        recovered: true,
        why: "25-27 holds all five terms (`Registries` normalises to `registry`)",
    },
    Case {
        qid: "llama2-q5",
        question: "In which month did Llama 2's training end, according to the model card?",
        key: "July",
        fixture: "llama2.txt",
        fixture_cited: &[(70, 79), (81, 81)],
        fixture_evidence: 64,
        full: "llama2.pdf.txt",
        // find "training" (ten hits), read 6641-6643, find "September".
        full_cited: &[
            (45, 47),
            (102, 104),
            (173, 178),
            (210, 215),
            (238, 240),
            (249, 251),
            (255, 259),
            (3006, 3008),
            (6623, 6625),
            (6641, 6643),
        ],
        full_evidence: 6585,
        cited_has_key: true,
        recovered: false,
        why: "the answer line holds only `llama`, `2`, `train`, the paper's commonest terms; \
              windows with `card`, `month` or `end` outrank it, and the cited 6625 already \
              said `July 2023` (the model chose September)",
    },
];

fn spans(pairs: &[(usize, usize)]) -> Vec<Span> {
    pairs.iter().map(|&(a, b)| Span::new(a, b)).collect()
}

/// The text of `cited` in `text`, lines 1-based inclusive.
fn cited_text(text: &str, cited: &[Span]) -> String {
    let lines: Vec<&str> = text.lines().collect();
    cited
        .iter()
        .flat_map(|s| lines[s.start - 1..s.end.min(lines.len())].iter())
        .copied()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs one case on `text` and checks it; returns the retry's tokens.
fn check(case: &Case, text: &str, cited: &[Span], evidence: usize, label: &str) -> usize {
    assert_eq!(
        cited_text(text, cited).contains(case.key),
        case.cited_has_key,
        "{} ({label}): the cited lines' hold on the key changed",
        case.qid
    );
    let got = follow_up(text, case.question, cited, FollowUpOptions::default());
    assert_eq!(got.tokens_est, estimate_tokens(&got.text));
    assert!(got.tokens_est > 0, "{} ({label}): empty retry", case.qid);
    assert!(got.spans.len() <= 3);
    for s in &got.spans {
        // The scored window (the span less one line of context) avoids the
        // cited lines; a span cut at the document's edge checks a little less.
        let (start, end) = (s.start + 1, s.end.saturating_sub(1));
        assert!(
            cited.iter().all(|c| end < c.start || start > c.end),
            "{} ({label}): window {start}-{end} overlaps the cited lines",
            case.qid
        );
    }
    let serves_answer = got
        .spans
        .iter()
        .any(|s| s.start <= evidence && evidence <= s.end);
    assert_eq!(
        serves_answer, case.recovered,
        "{} ({label}): recovered changed; spans {:?}; why it was {}: {}",
        case.qid, got.spans, case.recovered, case.why
    );
    if case.recovered {
        let best = got.spans[0];
        assert!(
            best.start <= evidence && evidence <= best.end,
            "{} ({label}): the answer is no longer the best window: {:?}",
            case.qid,
            got.spans
        );
        assert!(got.text.contains(case.key));
    }
    eprintln!(
        "{} ({label}): recovered={} retry_tokens={} spans={:?}",
        case.qid, serves_answer, got.tokens_est, got.spans
    );
    got.tokens_est
}

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/followup")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn benchmark_misses_on_fixtures() {
    for case in CASES {
        let text = fixture(case.fixture);
        check(
            case,
            &text,
            &spans(case.fixture_cited),
            case.fixture_evidence,
            "fixture",
        );
    }
}

#[test]
fn benchmark_misses_on_full_texts() {
    let Some(dir) = std::env::var_os("TRUSTY_SUMMARIZER_BENCH_TEXT").map(PathBuf::from) else {
        eprintln!(
            "SKIPPED benchmark_misses_on_full_texts: TRUSTY_SUMMARIZER_BENCH_TEXT is unset. \
             Set it to the benchmark's downloads/text directory (trusty-summarizer \
             docs/bench/2026-12-16-summarizer/downloads/text) to run the four misses on the \
             whole documents. benchmark_misses_on_fixtures covers the same cases."
        );
        return;
    };
    for case in CASES {
        let path = dir.join(case.full);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("TRUSTY_SUMMARIZER_BENCH_TEXT: {}: {e}", path.display()));
        check(
            case,
            &text,
            &spans(case.full_cited),
            case.full_evidence,
            "full text",
        );
    }
}

#[test]
fn key_terms_drop_question_words() {
    assert_eq!(
        key_terms("In which month did Llama 2's training end, according to the model card?"),
        ["month", "llama", "2", "train", "end", "model", "card"]
    );
}

#[test]
fn cited_lines_are_never_scored() {
    let text = "alder birch cedar\nnothing\nnothing\nnothing\nnothing\nalder birch\n";
    let q = "Where are alder, birch and cedar?";
    let free = follow_up(text, q, &[], FollowUpOptions::default());
    assert_eq!(free.spans[0], Span::new(1, 4));
    let cited = [Span::new(1, 1)];
    let got = follow_up(text, q, &cited, FollowUpOptions::default());
    assert_eq!(got.spans, [Span::new(5, 6)]);
    assert_eq!(got.text, "5: nothing\n6: alder birch");
}

#[test]
fn no_key_term_gives_an_empty_lookup() {
    let got = follow_up(
        "alpha\nbeta\n",
        "Who is it?",
        &[],
        FollowUpOptions::default(),
    );
    assert!(got.terms.is_empty() && got.spans.is_empty() && got.text.is_empty());
    assert_eq!(got.tokens_est, 0);
    let got = follow_up("alpha\nbeta\n", "gamma?", &[], FollowUpOptions::default());
    assert!(got.spans.is_empty() && got.text.is_empty());
}

#[test]
fn reader_follow_up_counts_the_retry_tokens() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let doc = root.join("rfc3849.txt");
    std::fs::write(&doc, fixture("rfc3849.txt")).unwrap();
    let mut config = Config::default();
    config.cache.dir = Some(tmp.path().join("cache"));
    let reader = Reader::new(
        config,
        BackendRegistry::with_builtins(),
        Converters::with_builtins(),
    )
    .unwrap();
    let q = CASES[2].question;
    let got = reader
        .follow_up(
            &doc,
            q,
            &[],
            std::slice::from_ref(&root),
            FollowUpOptions::default(),
        )
        .unwrap();
    assert!(got.text.contains("APNIC"));
    assert_eq!(got.tokens_est, estimate_tokens(&got.text));
    let outside = tmp.path().join("outside.txt");
    std::fs::write(&outside, "APNIC\n").unwrap();
    let err = reader
        .follow_up(&outside, q, &[], &[root], FollowUpOptions::default())
        .unwrap_err();
    assert!(matches!(err, Error::OutsideRoot { .. }), "{err}");
}
