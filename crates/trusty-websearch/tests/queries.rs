//! Acceptance criterion 1 of #12413: each of the test report's 24 queries
//! returns results, and the median reply time is under 2 s.
//!
//! Why: the port must match upstream's measured search behaviour (median
//! 0.75 s) on the same query set.
//! What: `fixtures/queries.tsv` holds the 24 queries (kind, query).
//! `all_queries_return_results` runs them one after another with limit 8 and
//! the engine skip off (every engine asked every time),
//! prints one line per query and the median, and needs the network, so it is
//! ignored by default.
//! Test: `fixture_has_24_queries` checks the fixture offline.

use std::time::{Duration, Instant};

const QUERIES: &str = include_str!("fixtures/queries.tsv");
const MEDIAN_LIMIT: Duration = Duration::from_secs(2);

fn queries() -> Vec<(&'static str, &'static str)> {
    QUERIES
        .lines()
        .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
        .filter_map(|line| line.split_once('\t'))
        .collect()
}

#[test]
fn fixture_has_24_queries() {
    let rows = queries();
    assert_eq!(rows.len(), 24);
    for kind in ["news", "docs", "fact", "ambig", "long"] {
        assert!(rows.iter().any(|(k, _)| *k == kind), "{kind} missing");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "network: 24 live searches"]
async fn all_queries_return_results() {
    let mut times = Vec::new();
    let mut empty = Vec::new();
    for (kind, query) in queries() {
        let started = Instant::now();
        // #12413: skip off, so every engine is asked on every query.
        let options = trusty_websearch::SearchOptions {
            limit: None,
            skip_failed_engines: false,
        };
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
    assert!(empty.is_empty(), "queries without results: {empty:?}");
    assert!(
        median < MEDIAN_LIMIT,
        "median {median:?} is not under {MEDIAN_LIMIT:?}"
    );
}
