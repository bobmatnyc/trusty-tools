//! `tokens_est` against measured token counts on the 2026-12-16 benchmark
//! (#13630, acceptance criterion 4).
//!
//! The fixture holds each document's piece counts (`count_pieces`) and its
//! measured prompt tokens, never the text, so the real weights in
//! `estimate_from` run here in CI.

use std::collections::BTreeMap;

use serde::Deserialize;
use trusty_summarizer::tokens::{Counts, estimate_from};

/// Largest allowed |estimate - measured| / measured, per format.
const BOUND: f64 = 0.25;

#[derive(Deserialize)]
struct Row {
    id: String,
    format: String,
    #[serde(flatten)]
    counts: Counts,
    measured: f64,
}

#[test]
fn estimate_within_bound_per_format() {
    let raw = include_str!("fixtures/estimate_bench.json");
    let rows: Vec<Row> = serde_json::from_str(raw).expect("fixture parses");
    assert_eq!(rows.len(), 19, "one row per benchmark document");
    // format -> (estimate sum, measured sum)
    let mut by_format: BTreeMap<&str, (f64, f64)> = BTreeMap::new();
    for row in &rows {
        assert!(row.measured > 0.0, "{}: measured must be positive", row.id);
        let f = by_format.entry(row.format.as_str()).or_default();
        f.0 += estimate_from(&row.counts) as f64;
        f.1 += row.measured;
    }
    for (format, (est, measured)) in &by_format {
        let off = (est - measured) / measured;
        assert!(
            off.abs() <= BOUND,
            "format {format}: tokens_est {est:.0} is {:+.1}% off measured {measured:.0} (bound {:.0}%)",
            off * 100.0,
            BOUND * 100.0
        );
    }
}
