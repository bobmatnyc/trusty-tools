//! Acceptance criterion 1 of #12413: each of the test report's 24 queries
//! returns results, and the median reply time is under 2 s.
//!
//! Why: the port must match upstream's measured search behaviour (median
//! 0.75 s) on the same query set.
//! What: `fixtures/queries.tsv` holds the 24 queries (kind, query). Both live
//! tests run them one after another with limit 8, print one line per query
//! and the median, and need the network, so they are ignored by default.
//! `all_queries_return_results` uses the shipped default options (engine skip
//! on) and asserts the 2 s median. `all_queries_return_results_skip_off` asks
//! every engine every time; it asserts results only and prints the median.
//! Test: `fixture_has_24_queries` checks the fixture offline.

use std::time::{Duration, Instant};

use trusty_websearch::SearchOptions;

const QUERIES: &str = include_str!("fixtures/queries.tsv");
const MEDIAN_LIMIT: Duration = Duration::from_secs(2);

fn queries() -> Vec<(&'static str, &'static str)> {
    QUERIES
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .filter_map(|line| line.split_once('\t'))
        .collect()
}

/// Runs every fixture query with `options`, printing one line per query and
/// a summary; returns the median reply time and the queries with no results.
async fn run_all(options: SearchOptions) -> (Duration, Vec<&'static str>) {
    let mut times = Vec::new();
    let mut empty = Vec::new();
    for (kind, query) in queries() {
        let started = Instant::now();
        let outcome = trusty_websearch::search_with(query, options).await;
        let elapsed = started.elapsed();
        times.push(elapsed);
        match outcome {
            Ok(report) => {
                let results = &report.results;
                let failed: Vec<String> = report.failed.iter().map(ToString::to_string).collect();
                let dated = results.iter().filter(|r| r.date.is_some()).count();
                let engines: std::collections::BTreeSet<&str> = results
                    .iter()
                    .flat_map(|r| r.engines.iter().copied())
                    .collect();
                println!(
                    "{:>5.2} s  {kind:<6} {:>2} results ({dated} dated) {engines:?} failed {failed:?}  {query}",
                    elapsed.as_secs_f64(),
                    results.len()
                );
            }
            Err(error) => {
                println!(
                    "{:>5.2} s  {kind:<6} ERROR {error}  {query}",
                    elapsed.as_secs_f64()
                );
                empty.push(query);
            }
        }
    }
    times.sort();
    let median = (times[times.len() / 2 - 1] + times[times.len() / 2]) / 2;
    println!(
        "\nMedian {:.2} s, max {:.2} s, over {} queries; {} without results",
        median.as_secs_f64(),
        times.last().map_or(0.0, Duration::as_secs_f64),
        times.len(),
        empty.len()
    );
    (median, empty)
}

#[test]
fn fixture_has_24_queries() {
    let rows = queries();
    assert_eq!(rows.len(), 24);
    for kind in ["news", "docs", "fact", "ambig", "long"] {
        assert!(rows.iter().any(|(k, _)| *k == kind), "{kind} missing");
    }
}

/// Why: criterion 1 is met at the configuration a library user gets.
/// What: shipped default options (engine skip on); asserts results and the
/// 2 s median.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "network: 24 live searches"]
async fn all_queries_return_results() {
    // See #12413: the median is asserted at the shipped default, skip on.
    let (median, empty) = run_all(SearchOptions::default()).await;
    assert!(empty.is_empty(), "queries without results: {empty:?}");
    assert!(
        median < MEDIAN_LIMIT,
        "median {median:?} is not under {MEDIAN_LIMIT:?}"
    );
}

/// Why: shows each engine's own behaviour, unmasked by the skip.
/// What: engine skip off; asserts results only, the median is printed for
/// information (a timing-out engine sets it).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "network: 24 live searches"]
async fn all_queries_return_results_skip_off() {
    // See #12413: no median assertion with the skip off.
    let options = SearchOptions {
        skip_failed_engines: false,
        ..SearchOptions::default()
    };
    let (_median, empty) = run_all(options).await;
    assert!(empty.is_empty(), "queries without results: {empty:?}");
}
